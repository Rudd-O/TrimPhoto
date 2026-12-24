//! Color management for TrimPhoto (SPEC §3, §8, §10).
//!
//! Wide-gamut color management: every opened image's color space is
//! detected from the file itself — an ICC profile in the container (JPEG
//! `APP2 ICC_PROFILE`, PNG `iCCP`), with an EXIF `ColorSpace` fallback for
//! JPEGs that carry no profile — and all resampling then happens in linear
//! light *in the file's own primaries*, so gamma-space mixing never touches
//! a wide-gamut source. On save the profile is re-embedded (JPEG `APP2`,
//! PNG `iCCP`), so a saved file keeps the color space it was opened with.
//!
//! Files without a profile are treated as sRGB (the PNG specification's
//! default; for JPEG the long-standing convention), which keeps the common
//! case on the byte-identical f32 fast path in `editing.rs`.
//!
//! The engine is the vendored lcms2 bindings (`vendor/lcms2`, a SPEC §11
//! exception): transforms run source-profile ↔ a virtual profile carrying the
//! same primaries with an identity transfer curve — i.e. 16-bit linear light
//! in the source's primaries — with lcms2 owning all transfer-function and
//! white-point bookkeeping.

use image::{DynamicImage, ImageBuffer, ImageFormat};
use lcms2::{self as cms, ToneCurve, cmsCIExyY, cmsCIExyYTRIPLE, cmsToneCurvePtrs};
use miniz_oxide::{deflate, inflate};
use std::sync::{Arc, OnceLock};

/// Where an [`ImageColorSpace`]'s knowledge came from (for tests and docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// No profile found; sRGB assumed (PNG default / JPEG convention).
    AssumedSrgb,
    /// An ICC profile was found in the container.
    Icc,
    /// JPEG EXIF `ColorSpace = 1` (sRGB).
    ExifSrgb,
    /// JPEG EXIF `ColorSpace = 2` (Adobe RGB, 1998).
    ExifAdobeRgb,
}

struct Inner {
    /// `None` for the sRGB fast path: no lcms handles at all, so `srgb()`
    /// costs nothing and behaves byte-identically to the pre-color-management
    /// code.
    profile: Option<Arc<cms::Profile>>,
    /// The same-primaries / identity-TRC virtual profile the transforms go
    /// through. Owned here — never read — so the transforms' raw pointers
    /// stay valid for as long as this space lives.
    #[allow(dead_code)]
    linear: Option<cms::Profile>,
    /// source profile ↔ linear-light virtual profile (16-bit), per depth.
    decode8: Option<cms::Transform>,
    decode16: Option<cms::Transform>,
    encode8: Option<cms::Transform>,
    encode16: Option<cms::Transform>,
    /// source profile → sRGB (perceptual), for the display-referred preview.
    display: Option<cms::Transform>,
    profile_bytes: Vec<u8>,
    source: Source,
}

/// A detected color space for one opened image.
#[derive(Clone)]
pub struct ImageColorSpace {
    inner: Arc<Inner>,
}

impl ImageColorSpace {
    /// The sRGB fast path: no profile, no lcms handles.
    pub fn srgb() -> ImageColorSpace {
        ImageColorSpace {
            inner: Arc::new(Inner {
                profile: None,
                linear: None,
                decode8: None,
                decode16: None,
                encode8: None,
                encode16: None,
                display: None,
                profile_bytes: Vec::new(),
                source: Source::AssumedSrgb,
            }),
        }
    }

    /// Detect the color space of `bytes` in `format` (SPEC §2, §10).
    pub fn detect(bytes: &[u8], format: ImageFormat) -> ImageColorSpace {
        let icc = match format {
            ImageFormat::Jpeg => extract_jpeg_icc(bytes),
            ImageFormat::Png => extract_png_iccp(bytes),
            _ => None,
        };
        // An ICC profile in the container wins. An unparseable profile falls
        // through to the assumptions below.
        if let Some(cs) =
            icc.and_then(|profile| ImageColorSpace::from_profile_bytes(profile, Source::Icc))
        {
            return cs;
        }
        if format == ImageFormat::Jpeg {
            // EXIF ColorSpace fallback: 1 = sRGB, 2 = Adobe RGB (1998);
            // 65535 (uncalibrated) and anything else: sRGB assumed.
            match extract_jpeg_exif_color_space(bytes) {
                Some(1) => return ImageColorSpace::srgb(),
                Some(2) => {
                    if let Some(cs) = ImageColorSpace::from_profile_bytes(
                        adobe_rgb_profile(),
                        Source::ExifAdobeRgb,
                    ) {
                        return cs;
                    }
                }
                _ => {}
            }
        }
        ImageColorSpace::srgb()
    }

    fn from_profile_bytes(bytes: Vec<u8>, source: Source) -> Option<ImageColorSpace> {
        let profile = Arc::new(cms::Profile::from_memory(&bytes)?);
        let linear = virtual_linear_profile(&profile)?;
        let srgb = srgb_virtual_profile();
        let decode8 = cms::Transform::new(
            &profile,
            cms::TYPE_RGB_8,
            &linear,
            cms::TYPE_RGB_16,
            cms::INTENT_ABSOLUTE_COLORIMETRIC,
        );
        let decode16 = cms::Transform::new(
            &profile,
            cms::TYPE_RGB_16,
            &linear,
            cms::TYPE_RGB_16,
            cms::INTENT_ABSOLUTE_COLORIMETRIC,
        );
        let encode8 = cms::Transform::new(
            &linear,
            cms::TYPE_RGB_16,
            &profile,
            cms::TYPE_RGB_8,
            cms::INTENT_ABSOLUTE_COLORIMETRIC,
        );
        let encode16 = cms::Transform::new(
            &linear,
            cms::TYPE_RGB_16,
            &profile,
            cms::TYPE_RGB_16,
            cms::INTENT_ABSOLUTE_COLORIMETRIC,
        );
        let display = cms::Transform::new(
            &profile,
            cms::TYPE_RGB_8,
            srgb,
            cms::TYPE_RGB_8,
            cms::INTENT_PERCEPTUAL,
        );
        // A profile we cannot transform through is no better than no profile:
        // fall back to the sRGB assumption rather than half-manage the image.
        if decode8.is_none()
            || decode16.is_none()
            || encode8.is_none()
            || encode16.is_none()
            || display.is_none()
        {
            return None;
        }
        let inner = Inner {
            decode8,
            decode16,
            encode8,
            encode16,
            display,
            profile: Some(profile),
            linear: Some(linear),
            profile_bytes: bytes,
            source,
        };
        Some(ImageColorSpace {
            inner: Arc::new(inner),
        })
    }

    /// True when the sRGB fast path applies (no profile, no lcms work).
    pub fn is_srgb(&self) -> bool {
        self.inner.profile.is_none()
    }

    pub fn source(&self) -> Source {
        self.inner.source
    }

    /// The profile bytes to re-embed on save, when there are any.
    pub fn profile_bytes(&self) -> Option<&[u8]> {
        if self.inner.profile_bytes.is_empty() {
            None
        } else {
            Some(&self.inner.profile_bytes)
        }
    }

    /// Packed 8-bit samples → packed 16-bit linear light (3 channels each).
    pub fn decode_linear_u8(&self, samples: &[u8], out: &mut Vec<u16>) {
        let Some(t) = &self.inner.decode8 else {
            return;
        };
        let pixels = samples.len() / 3;
        out.clear();
        out.resize(pixels * 3, 0);
        t.run_rgb8_to_rgb16(samples, out, pixels as u32);
    }

    /// Packed 16-bit samples → packed 16-bit linear light.
    pub fn decode_linear_u16(&self, samples: &[u16], out: &mut Vec<u16>) {
        let Some(t) = &self.inner.decode16 else {
            return;
        };
        let pixels = samples.len() / 3;
        out.clear();
        out.resize(pixels * 3, 0);
        t.run_rgb16_to_rgb16(samples, out, pixels as u32);
    }

    /// Packed 16-bit linear light → packed 8-bit samples.
    pub fn encode_to_u8(&self, linear: &[u16], out: &mut Vec<u8>) {
        let Some(t) = &self.inner.encode8 else {
            return;
        };
        let pixels = linear.len() / 3;
        out.clear();
        out.resize(pixels * 3, 0);
        t.run_rgb16_to_rgb8(linear, out, pixels as u32);
    }

    /// Packed 16-bit linear light → packed 16-bit samples.
    pub fn encode_to_u16(&self, linear: &[u16], out: &mut Vec<u16>) {
        let Some(t) = &self.inner.encode16 else {
            return;
        };
        let pixels = linear.len() / 3;
        out.clear();
        out.resize(pixels * 3, 0);
        t.run_rgb16_to_rgb16(linear, out, pixels as u32);
    }

    /// Display-referred preview conversion: file samples → sRGB samples for
    /// the cairo preview surface (SPEC §8). `None` on the sRGB fast path,
    /// where the preview pixels are already display-correct.
    pub fn display_u8(&self, samples: &[u8]) -> Option<Vec<u8>> {
        let t = self.inner.display.as_ref()?;
        let pixels = samples.len() / 3;
        let mut buf = vec![0u8; pixels * 3];
        t.run_rgb8_to_rgb8(samples, &mut buf, pixels as u32);
        Some(buf)
    }

    /// [`display_u8`](Self::display_u8) over packed **RGBA** bytes: the RGB
    /// channels are converted file-space → sRGB, the alpha channel passes
    /// through untouched. `None` on the sRGB fast path.
    pub fn display_u8_rgba(&self, rgba: &[u8]) -> Option<Vec<u8>> {
        let t = self.inner.display.as_ref()?;
        let pixels = rgba.len() / 4;
        let mut rgb = vec![0u8; pixels * 3];
        for i in 0..pixels {
            rgb[i * 3] = rgba[i * 4];
            rgb[i * 3 + 1] = rgba[i * 4 + 1];
            rgb[i * 3 + 2] = rgba[i * 4 + 2];
        }
        let mut out_rgb = vec![0u8; pixels * 3];
        t.run_rgb8_to_rgb8(&rgb, &mut out_rgb, pixels as u32);
        let mut out = vec![0u8; pixels * 4];
        for i in 0..pixels {
            out[i * 4] = out_rgb[i * 3];
            out[i * 4 + 1] = out_rgb[i * 3 + 1];
            out[i * 4 + 2] = out_rgb[i * 3 + 2];
            out[i * 4 + 3] = rgba[i * 4 + 3];
        }
        Some(out)
    }

    /// The display-referred copy of `image` for the preview surface
    /// (SPEC §8): file-space samples → sRGB, repacked as 8-bit RGBA. `None`
    /// on the sRGB fast path, where the preview pixels are already
    /// display-correct and the caller should use the image unchanged.
    pub fn display_referred(&self, image: &DynamicImage) -> Option<DynamicImage> {
        let rgba = image.to_rgba8();
        let (w, h) = rgba.dimensions();
        let converted = self.display_u8_rgba(rgba.as_raw())?;
        Some(DynamicImage::ImageRgba8(
            ImageBuffer::from_raw(w, h, converted).expect("dimensions fit"),
        ))
    }
}

// --------------------------------------------------------------------------
// Virtual profiles
// --------------------------------------------------------------------------

/// A profile with the same primaries and white point as `source` but an
/// identity transfer curve: its "encoded" values *are* linear light, in the
/// source's own primaries. Transforms between it and the source are exactly
/// "apply / undo the source's transfer function", with lcms2 owning the
/// direction and white-point bookkeeping.
///
/// lcms2 takes ownership of the tone curves handed to `cmsCreateRGBProfile`,
/// so the curve is `mem::forget`ted rather than double-freed.
fn virtual_linear_profile(source: &cms::Profile) -> Option<cms::Profile> {
    let r = cms::read_xyz(source, cms::TAG_RXYZ)?;
    let g = cms::read_xyz(source, cms::TAG_GXYZ)?;
    let b = cms::read_xyz(source, cms::TAG_BXYZ)?;
    let w = cms::read_xyz(source, cms::TAG_WTPT)?;
    let mut r_xy = cmsCIExyY::default();
    let mut g_xy = cmsCIExyY::default();
    let mut b_xy = cmsCIExyY::default();
    let mut w_xy = cmsCIExyY::default();
    unsafe {
        cms::cmsXYZ2xyY(&mut r_xy, &r);
        cms::cmsXYZ2xyY(&mut g_xy, &g);
        cms::cmsXYZ2xyY(&mut b_xy, &b);
        cms::cmsXYZ2xyY(&mut w_xy, &w);
    }
    let primaries = cmsCIExyYTRIPLE {
        Red: r_xy,
        Green: g_xy,
        Blue: b_xy,
    };
    let identity = ToneCurve::gamma(1.0)?;
    let curves = cmsToneCurvePtrs {
        red: identity.as_raw(),
        green: identity.as_raw(),
        blue: identity.as_raw(),
    };
    let profile = cms::Profile::rgb(&w_xy, &primaries, &curves)?;
    std::mem::forget(identity);
    Some(profile)
}

fn srgb_curve_table() -> Vec<f32> {
    (0..=1024u32)
        .map(|i| {
            let v = i as f32 / 1024.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
        .collect()
}

/// The sRGB virtual profile (D65, sRGB primaries, sRGB piecewise curve),
/// built once per process and cached for the life of it.
fn srgb_virtual_profile() -> &'static cms::Profile {
    static CACHE: OnceLock<cms::Profile> = OnceLock::new();
    CACHE.get_or_init(|| {
        let white = cmsCIExyY {
            x: 0.3127,
            y: 0.3290,
            Y: 1.0,
        };
        let primaries = cmsCIExyYTRIPLE {
            Red: cmsCIExyY {
                x: 0.64,
                y: 0.33,
                Y: 1.0,
            },
            Green: cmsCIExyY {
                x: 0.30,
                y: 0.60,
                Y: 1.0,
            },
            Blue: cmsCIExyY {
                x: 0.15,
                y: 0.06,
                Y: 1.0,
            },
        };
        let curve = ToneCurve::tabulated(&srgb_curve_table()).expect("sRGB curve");
        let curves = cmsToneCurvePtrs {
            red: curve.as_raw(),
            green: curve.as_raw(),
            blue: curve.as_raw(),
        };
        let p = cms::Profile::rgb(&white, &primaries, &curves).expect("sRGB profile");
        std::mem::forget(curve);
        p
    })
}

/// Adobe RGB (1998): D65 white, gamma 2.2 — the EXIF `ColorSpace = 2` space.
fn adobe_rgb_profile() -> Vec<u8> {
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let white = cmsCIExyY {
                x: 0.3127,
                y: 0.3290,
                Y: 1.0,
            };
            let primaries = cmsCIExyYTRIPLE {
                Red: cmsCIExyY {
                    x: 0.64,
                    y: 0.33,
                    Y: 1.0,
                },
                Green: cmsCIExyY {
                    x: 0.29,
                    y: 0.60,
                    Y: 1.0,
                },
                Blue: cmsCIExyY {
                    x: 0.15,
                    y: 0.06,
                    Y: 1.0,
                },
            };
            let curve = ToneCurve::gamma(2.2).expect("gamma 2.2");
            let curves = cmsToneCurvePtrs {
                red: curve.as_raw(),
                green: curve.as_raw(),
                blue: curve.as_raw(),
            };
            let p = cms::Profile::rgb(&white, &primaries, &curves).expect("Adobe RGB profile");
            std::mem::forget(curve);
            p.save_to_memory()
        })
        .clone()
}

// --------------------------------------------------------------------------
// Container parsing: JPEG APP2 ICC_PROFILE, JPEG EXIF ColorSpace, PNG iCCP
// --------------------------------------------------------------------------

fn read_u16be(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

/// Reassemble a JPEG's `APP2 ICC_PROFILE` segments (seq-ordered chunks).
pub fn extract_jpeg_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut chunks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut total = 0u8;
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            break;
        }
        let marker = bytes[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break; // SOS / EOI: no more metadata
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = read_u16be(&bytes[i + 2..i + 4]) as usize;
        if len < 2 {
            break;
        }
        let payload = &bytes[i + 4..(i + 2 + len).min(bytes.len())];
        if marker == 0xE2 && payload.starts_with(b"ICC_PROFILE\0") && payload.len() >= 14 {
            total = payload[13];
            chunks.push((payload[12], payload[14..].to_vec()));
        }
        i += 2 + len;
    }
    if total == 0 || chunks.len() != total as usize {
        return None;
    }
    chunks.sort_by_key(|(seq, _)| *seq);
    let mut out = Vec::new();
    for (_, data) in chunks {
        out.extend_from_slice(&data);
    }
    Some(out)
}

/// The JPEG EXIF `ColorSpace` tag (0xA001), if an APP1/Exif block carries it.
pub fn extract_jpeg_exif_color_space(bytes: &[u8]) -> Option<u16> {
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            break;
        }
        let marker = bytes[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = read_u16be(&bytes[i + 2..i + 4]) as usize;
        let payload = &bytes[i + 4..(i + 2 + len).min(bytes.len())];
        if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            return exif_color_space(&payload[6..]);
        }
        i += 2 + len;
    }
    None
}

fn exif_color_space(tiff: &[u8]) -> Option<u16> {
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16at = |off: usize| -> Option<u16> {
        let b: [u8; 2] = [*tiff.get(off)?, *tiff.get(off + 1)?];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32at = |off: usize| -> Option<u32> {
        let b: [u8; 4] = [
            *tiff.get(off)?,
            *tiff.get(off + 1)?,
            *tiff.get(off + 2)?,
            *tiff.get(off + 3)?,
        ];
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let ifd0 = u32at(4)? as usize;
    let count = u16at(ifd0)? as usize;
    for n in 0..count {
        let ent = ifd0 + 2 + n * 12;
        if u16at(ent)? == 0xA001 {
            // ColorSpace: SHORT; the value lives in the 4-byte value field.
            return u16at(ent + 8);
        }
    }
    None
}

/// A PNG's `iCCP` chunk, zlib-inflated back to raw ICC bytes.
pub fn extract_png_iccp(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut i = 8usize;
    while i + 8 <= bytes.len() {
        let len = u32::from_be_bytes([
            *bytes.get(i)?,
            *bytes.get(i + 1)?,
            *bytes.get(i + 2)?,
            *bytes.get(i + 3)?,
        ]) as usize;
        let kind = &bytes[i + 4..i + 8];
        let data = bytes.get(i + 8..i + 8 + len)?;
        if kind == b"iCCP" {
            let nul = data.iter().position(|&b| b == 0)?;
            let method = *data.get(nul + 1)?;
            if method != 0 {
                return None; // only zlib compression is specified for iCCP
            }
            return inflate::decompress_to_vec_zlib(&data[nul + 2..]).ok();
        }
        if kind == b"IDAT" {
            break;
        }
        i += 12 + len;
    }
    None
}

// --------------------------------------------------------------------------
// Profile embedding on save (SPEC §10)
// --------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB88320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        table[i as usize] = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Splice `APP2 ICC_PROFILE` segment(s) in right after the JPEG's SOI.
pub fn embed_jpeg_icc(jpeg: &[u8], profile: &[u8]) -> Vec<u8> {
    // The 16-bit length field includes its own 2 bytes, so a segment holds at
    // most 65535 - 2 (marker) - 2 (length) - 14 ("ICC_PROFILE\0"+seq+total)
    // = 65517 profile bytes.
    let per_chunk = 65517;
    let chunks: Vec<&[u8]> = profile.chunks(per_chunk).collect();
    let total = chunks.len() as u8;
    let mut segments = Vec::new();
    for (n, data) in chunks.iter().enumerate() {
        let payload_len = 16 + data.len(); // length field counts itself
        segments.extend_from_slice(&[0xFF, 0xE2]);
        segments.extend_from_slice(&(payload_len as u16).to_be_bytes());
        segments.extend_from_slice(b"ICC_PROFILE\0");
        segments.push((n as u8) + 1);
        segments.push(total);
        segments.extend_from_slice(data);
    }
    let mut out = Vec::with_capacity(jpeg.len() + segments.len());
    out.extend_from_slice(&jpeg[..2.min(jpeg.len())]);
    out.extend_from_slice(&segments);
    out.extend_from_slice(&jpeg[2.min(jpeg.len())..]);
    out
}

/// Insert an `iCCP` chunk right after the PNG's IHDR.
pub fn embed_png_iccp(png: &[u8], profile: &[u8]) -> Vec<u8> {
    let chunk = iccp_chunk(profile);
    // Insert after IHDR: 8 (signature) + 4 + 4 + 13 + 4 = 33 bytes.
    let at = 33usize.min(png.len());
    let mut out = Vec::with_capacity(png.len() + chunk.len());
    out.extend_from_slice(&png[..at]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&png[at..]);
    out
}

/// Re-embed the source's ICC profile into encoded output bytes (SPEC §4):
/// JPEG gets `APP2 ICC_PROFILE` segments, PNG an `iCCP` chunk; other formats
/// — and profile-free sources, whose sRGB assumption carries no bytes — pass
/// through unchanged.
pub fn embed_color_profile(bytes: &[u8], format: ImageFormat, cs: &ImageColorSpace) -> Vec<u8> {
    let Some(profile) = cs.profile_bytes() else {
        return bytes.to_vec();
    };
    match format {
        ImageFormat::Jpeg => embed_jpeg_icc(bytes, profile),
        ImageFormat::Png => embed_png_iccp(bytes, profile),
        _ => bytes.to_vec(),
    }
}

fn iccp_chunk(profile: &[u8]) -> Vec<u8> {
    let name = b"ICC Profile\0";
    let mut data = Vec::with_capacity(name.len() + 1 + profile.len() + 8);
    data.extend_from_slice(name);
    data.push(0); // zlib compression method
    data.extend_from_slice(&deflate::compress_to_vec_zlib(profile, 9));
    let mut chunk = Vec::with_capacity(12 + data.len());
    chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(b"iCCP");
    chunk.extend_from_slice(&data);
    let crc = crc32(&chunk[4..]);
    chunk.extend_from_slice(&crc.to_be_bytes());
    chunk
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// Display P3: DCI-P3 primaries, D65 white, sRGB transfer curve.
    fn display_p3_bytes() -> Vec<u8> {
        let white = cmsCIExyY {
            x: 0.3127,
            y: 0.3290,
            Y: 1.0,
        };
        let primaries = cmsCIExyYTRIPLE {
            Red: cmsCIExyY {
                x: 0.680,
                y: 0.320,
                Y: 1.0,
            },
            Green: cmsCIExyY {
                x: 0.265,
                y: 0.690,
                Y: 1.0,
            },
            Blue: cmsCIExyY {
                x: 0.150,
                y: 0.060,
                Y: 1.0,
            },
        };
        let curve = ToneCurve::tabulated(&srgb_curve_table()).expect("curve");
        let curves = cmsToneCurvePtrs {
            red: curve.as_raw(),
            green: curve.as_raw(),
            blue: curve.as_raw(),
        };
        let p = cms::Profile::rgb(&white, &primaries, &curves).expect("P3 profile");
        std::mem::forget(curve);
        p.save_to_memory()
    }

    /// SOI + (optionally split) APP2 ICC segments + EOI.
    fn synthetic_jpeg_with_icc(profile: &[u8], split: bool) -> Vec<u8> {
        if !split {
            return embed_jpeg_icc(&[0xFF, 0xD8, 0xFF, 0xD9], profile);
        }
        // Two out-of-order APP2 segments: reassembly must sort by seq.
        let half = profile.len() / 2;
        let mut out = vec![0xFF, 0xD8];
        for (seq, data) in [(2u8, &profile[half..]), (1u8, &profile[..half])] {
            let payload_len = 16 + data.len(); // length field counts itself
            out.extend_from_slice(&[0xFF, 0xE2]);
            out.extend_from_slice(&(payload_len as u16).to_be_bytes());
            out.extend_from_slice(b"ICC_PROFILE\0");
            out.push(seq);
            out.push(2);
            out.extend_from_slice(data);
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// PNG signature + IHDR(1x1) + iCCP + tail (detection never decodes).
    fn synthetic_png_with_iccp(profile: &[u8]) -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&13u32.to_be_bytes());
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 2, 0, 0]);
        ihdr.extend_from_slice(&crc32(&ihdr[4..]).to_be_bytes());
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&iccp_chunk(profile));
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn bare_files_assume_srgb() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xD9];
        let cs = ImageColorSpace::detect(&jpeg, ImageFormat::Jpeg);
        assert!(cs.is_srgb());
        assert_eq!(cs.source(), Source::AssumedSrgb);
        assert!(cs.profile_bytes().is_none());
    }

    #[test]
    fn jpeg_icc_roundtrips_in_order() {
        let profile = display_p3_bytes();
        for split in [false, true] {
            let jpeg = synthetic_jpeg_with_icc(&profile, split);
            let cs = ImageColorSpace::detect(&jpeg, ImageFormat::Jpeg);
            assert!(!cs.is_srgb());
            assert_eq!(cs.source(), Source::Icc);
            assert_eq!(cs.profile_bytes(), Some(profile.as_slice()));
        }
    }

    #[test]
    fn png_iccp_roundtrips() {
        let profile = display_p3_bytes();
        let png = synthetic_png_with_iccp(&profile);
        let cs = ImageColorSpace::detect(&png, ImageFormat::Png);
        assert_eq!(cs.source(), Source::Icc);
        assert_eq!(cs.profile_bytes(), Some(profile.as_slice()));
    }

    #[test]
    fn exif_color_space_fallback() {
        // APP1/Exif TIFF with ColorSpace = 2 (Adobe RGB).
        let mut tiff = vec![b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00];
        tiff.extend_from_slice(&1u16.to_le_bytes()); // one entry
        tiff.extend_from_slice(&0xA001u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes()); // count
        tiff.extend_from_slice(&2u16.to_le_bytes()); // value: Adobe RGB
        tiff.extend_from_slice(&0u16.to_le_bytes());
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[0xFF, 0xE1]);
        jpeg.extend_from_slice(&((6 + tiff.len()) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let cs = ImageColorSpace::detect(&jpeg, ImageFormat::Jpeg);
        assert!(!cs.is_srgb(), "Adobe RGB must not take the sRGB path");
        assert_eq!(cs.source(), Source::ExifAdobeRgb);
    }

    #[test]
    fn p3_red_decodes_to_linear_red_and_roundtrips() {
        let profile = display_p3_bytes();
        let cs =
            ImageColorSpace::from_profile_bytes(profile.clone(), Source::Icc).expect("profiled");
        // Pure P3 red: linear light is (1, 0, 0) → 65535, 0, 0.
        let red = [255u8, 0, 0];
        let mut lin = Vec::new();
        cs.decode_linear_u8(&red, &mut lin);
        assert_eq!(lin.len(), 3);
        assert!(lin[0] > 65000, "red linear: {:?}", lin);
        assert!(lin[1] < 64 && lin[2] < 64, "red linear: {:?}", lin);
        // Flat mid-grey survives decode → encode within a code or so.
        let grey = [128u8, 128, 128];
        let mut lin = Vec::new();
        cs.decode_linear_u8(&grey, &mut lin);
        let mut back = Vec::new();
        cs.encode_to_u8(&lin, &mut back);
        for (b, g) in back.iter().zip(grey.iter()) {
            assert!(b.abs_diff(*g) <= 1, "{back:?} vs {grey:?}");
        }
        // The sRGB virtual profile decodes 128 to ~0.2158 linear, which
        // validates the transfer-curve direction end to end.
        let srgb = ImageColorSpace::from_profile_bytes(
            srgb_virtual_profile().save_to_memory(),
            Source::Icc,
        )
        .expect("srgb profiled");
        let mut lin = Vec::new();
        srgb.decode_linear_u8(&grey, &mut lin);
        let expected = (0.2158 * 65535.0) as u16;
        assert!(
            lin[0].abs_diff(expected) <= 16,
            "128 sRGB decoded to {:?}, expected ~{expected}",
            lin
        );
    }

    #[test]
    fn display_conversion_maps_wide_gamut_into_srgb() {
        let profile = display_p3_bytes();
        let cs = ImageColorSpace::from_profile_bytes(profile, Source::Icc).expect("profiled");
        // Pure P3 red is outside the sRGB gamut: perceptual intent lands it
        // on the sRGB red boundary with no green/blue contamination.
        let red = cs.display_u8(&[255, 0, 0]).expect("display transform");
        assert_eq!(red.len(), 3);
        assert!(red[0] >= 250 && red[1] < 32 && red[2] < 32, "red: {red:?}");
        // Neutrals survive exactly: same white point and transfer curve mean
        // grey in, grey out (validates TRC direction + white-point handling).
        let grey = cs.display_u8(&[128, 128, 128]).expect("display transform");
        for (o, g) in grey.iter().zip([128u8; 3]) {
            assert!(o.abs_diff(g) <= 2, "grey: {grey:?}");
        }
        // A saturated P3 color inside neither boundary is remapped, proving
        // the preview path color-manages rather than passing bytes through.
        let warm = cs.display_u8(&[200, 50, 50]).expect("display transform");
        assert!(
            warm.iter()
                .zip([200u8, 50, 50])
                .any(|(o, i)| o.abs_diff(i) >= 8),
            "warm: {warm:?} vs [200, 50, 50]"
        );
    }

    #[test]
    fn embed_jpeg_icc_survives_reassembly() {
        let profile = display_p3_bytes();
        let jpeg = synthetic_jpeg_with_icc(&profile, false);
        assert_eq!(extract_jpeg_icc(&jpeg).as_deref(), Some(profile.as_slice()));
    }

    #[test]
    fn embed_jpeg_icc_splits_large_profiles() {
        // A blob larger than one APP2 segment's capacity must round-trip
        // through multiple seq-ordered segments.
        let blob: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let jpeg = embed_jpeg_icc(&[0xFF, 0xD8, 0xFF, 0xD9], &blob);
        assert_eq!(extract_jpeg_icc(&jpeg).as_deref(), Some(blob.as_slice()));
    }

    #[test]
    fn embed_color_profile_dispatches_per_format() {
        let profile = display_p3_bytes();
        let cs =
            ImageColorSpace::from_profile_bytes(profile.clone(), Source::Icc).expect("profiled");
        // JPEG: APP2 segments that reassemble to the profile.
        let jpeg = embed_color_profile(&[0xFF, 0xD8, 0xFF, 0xD9], ImageFormat::Jpeg, &cs);
        assert_eq!(extract_jpeg_icc(&jpeg).as_deref(), Some(profile.as_slice()));
        // PNG: an iCCP chunk that inflates back to the profile.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&13u32.to_be_bytes());
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 2, 0, 0]);
        ihdr.extend_from_slice(&crc32(&ihdr[4..]).to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&[0xFF, 0xD9]);
        let png = embed_color_profile(&png, ImageFormat::Png, &cs);
        assert_eq!(extract_png_iccp(&png).as_deref(), Some(profile.as_slice()));
        // Profile-free sources pass bytes through unchanged.
        let plain = ImageColorSpace::srgb();
        let bytes = [1u8, 2, 3, 4, 5];
        assert_eq!(
            embed_color_profile(&bytes, ImageFormat::Jpeg, &plain),
            bytes
        );
        assert_eq!(embed_color_profile(&bytes, ImageFormat::Png, &plain), bytes);
    }

    #[test]
    fn display_referred_converts_and_preserves_alpha() {
        let cs =
            ImageColorSpace::from_profile_bytes(display_p3_bytes(), Source::Icc).expect("profiled");
        let mut raw = vec![0u8; 2 * 2 * 4];
        // Opaque P3 red …
        raw[0..4].copy_from_slice(&[255, 0, 0, 255]);
        // … and a fully transparent pixel whose RGB is garbage.
        raw[4..8].copy_from_slice(&[99, 88, 77, 0]);
        let img = DynamicImage::ImageRgba8(ImageBuffer::from_raw(2, 2, raw.clone()).expect("dims"));
        let shown = cs.display_referred(&img).expect("display-referred");
        let out = shown.to_rgba8();
        assert_eq!(out.dimensions(), (2, 2));
        // Opaque P3 red lands in the sRGB gamut (perceptual boundary).
        let p = out.get_pixel(0, 0);
        assert!(p[0] >= 250 && p[1] < 32 && p[2] < 32, "red: {p:?}");
        assert_eq!(p[3], 255);
        // Alpha passes through untouched; the (invisible) RGB of a fully
        // transparent pixel is color-managed like any other — harmless,
        // since the preview surface blends it away.
        let q = out.get_pixel(1, 0);
        assert_eq!(q[3], 0);
    }

    #[test]
    fn managed_resize_preserves_flat_colors_and_mixes_in_linear_light() {
        // Adobe RGB (gamma 2.2, EXIF `ColorSpace = 2`'s space) — a TRC that
        // differs from sRGB's, so the profile path is really exercised.
        let cs = ImageColorSpace::from_profile_bytes(adobe_rgb_profile(), Source::ExifAdobeRgb)
            .expect("profiled");
        assert!(!cs.is_srgb());

        // Flat mid-grey survives the decode → resize → encode round trip.
        let flat = DynamicImage::ImageRgba8(ImageBuffer::from_fn(4, 4, |_, _| {
            Rgba([128, 128, 128, 255])
        }));
        let small =
            crate::editing::resize_image_managed(&flat, 2, 2, &cs, &|| false).expect("resize");
        for p in small.to_rgba8().pixels() {
            for ch in 0..3 {
                assert!(p[ch].abs_diff(128) <= 1, "flat grey drifted: {p:?}");
            }
            assert_eq!(p[3], 255);
        }

        // 2×2 red/green checkerboard → 1×1: linear-light mixing gives
        // 0.5^(1/2.2) ≈ 0.73 per channel ≈ 186; gamma-space averaging would
        // give ≈ 128. The gap is the whole point of the profile path.
        let mut raw = vec![0u8; 2 * 2 * 4];
        raw[0..4].copy_from_slice(&[255, 0, 0, 255]);
        raw[4..8].copy_from_slice(&[0, 255, 0, 255]);
        raw[8..12].copy_from_slice(&[0, 255, 0, 255]);
        raw[12..16].copy_from_slice(&[255, 0, 0, 255]);
        let checker = DynamicImage::ImageRgba8(ImageBuffer::from_raw(2, 2, raw).expect("dims"));
        let one =
            crate::editing::resize_image_managed(&checker, 1, 1, &cs, &|| false).expect("resize");
        let one_img = one.to_rgba8();
        let p = one_img.get_pixel(0, 0);
        assert!(
            (175..=195).contains(&p[0]) && (175..=195).contains(&p[1]),
            "checkerboard mixed in gamma space? {p:?}"
        );
        assert!(p[2] < 20, "blue garbage: {p:?}");
        assert_eq!(p[3], 255);
    }

    #[test]
    fn managed_resize_polls_cancellation_inside_its_loops() {
        // SPEC §8: cancellation is polled inside the profiled path's own
        // per-pixel loops (source unpack, premultiply, output, repack), not
        // only between stages — a cancel lands mid-resize.
        let cs = ImageColorSpace::from_profile_bytes(adobe_rgb_profile(), Source::ExifAdobeRgb)
            .expect("profiled");
        let img = DynamicImage::ImageRgba8(ImageBuffer::from_fn(64, 64, |x, y| {
            Rgba([x as u8, y as u8, 7, 255])
        }));

        // A predicate that always fires cancels at the first check (i == 0).
        assert_eq!(
            crate::editing::resize_image_managed(&img, 32, 32, &cs, &|| true)
                .unwrap_err()
                .to_string(),
            "cancelled"
        );
        // A predicate that never fires completes the same resize.
        let ok =
            crate::editing::resize_image_managed(&img, 32, 32, &cs, &|| false).expect("resize");
        assert_eq!((ok.width(), ok.height()), (32, 32));

        // A predicate that fires on its second call cancels mid-loop: the
        // loops check every 64K pixels, and 512x256 = 131072 pixels has a
        // second check at i = 65536 — so the cancel lands inside the unpack
        // loop, after 64K pixels of work, not at a stage boundary.
        let big = DynamicImage::ImageRgba8(ImageBuffer::from_fn(512, 256, |x, y| {
            Rgba([x as u8, y as u8, 7, 255])
        }));
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let pred = || calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
        assert_eq!(
            crate::editing::resize_image_managed(&big, 32, 32, &cs, &pred)
                .unwrap_err()
                .to_string(),
            "cancelled"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
