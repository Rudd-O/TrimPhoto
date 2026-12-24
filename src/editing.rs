//! Image-processing operations used by TrimPhoto.
//!
//! The functions in this module are intentionally independent from GTK so they
//! can be unit-tested without a display server.

use crate::color::ImageColorSpace;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{
    ColorType, DynamicImage, GenericImageView, ImageBuffer, ImageFormat, Rgb, RgbImage, Rgba,
};
use std::fs::File;
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};

pub type EditResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Output formats that can be selected in the Convert operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    Jpeg,
    Png,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }

    pub fn image_format(self) -> ImageFormat {
        match self {
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Png => ImageFormat::Png,
        }
    }
}

/// Load an image from disk.
pub fn load_image(path: &Path) -> EditResult<DynamicImage> {
    Ok(image::open(path)?)
}

/// Decode an image from a byte buffer, returning both the pixels and the
/// format that was detected.
///
/// The UI uses this after reading bytes through GIO so remote gvfs files work
/// the same way as local files.
pub fn load_image_from_bytes(bytes: &[u8]) -> EditResult<(DynamicImage, ImageFormat)> {
    let format = image::guess_format(bytes)?;
    let image = image::load_from_memory_with_format(bytes, format)?;
    Ok((image, format))
}

/// Composite any alpha channel onto a white background (SPEC §3).
///
/// JPEG cannot store transparency. The `image` crate's JPEG encoder would
/// otherwise drop the alpha channel and keep the raw RGB of transparent
/// pixels — usually black garbage — so converting to JPEG must composite
/// explicitly. Images without alpha are returned unchanged.
pub fn flatten_onto_white(image: &DynamicImage) -> DynamicImage {
    let has_alpha = matches!(
        image.color(),
        ColorType::Rgba8
            | ColorType::Rgba16
            | ColorType::Rgba32F
            | ColorType::La8
            | ColorType::La16
    );
    if !has_alpha {
        return image.clone();
    }
    let rgba = image.to_rgba8();
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let a = f64::from(pixel.0[3]) / 255.0;
        let blend = |v: u8| (f64::from(v) * a + 255.0 * (1.0 - a)).round() as u8;
        out.put_pixel(
            x,
            y,
            Rgb([blend(pixel.0[0]), blend(pixel.0[1]), blend(pixel.0[2])]),
        );
    }
    DynamicImage::ImageRgb8(out)
}

/// Encode an image to a byte buffer in the requested format.
///
/// JPEG uses the quality slider; PNG always encodes at the maximum
/// compression effort (SPEC §7).  Other formats use the encoder defaults. Images with alpha are composited onto
/// white first when the target is JPEG (SPEC §3).
pub fn encode_image(image: &DynamicImage, format: ImageFormat, quality: u8) -> EditResult<Vec<u8>> {
    let mut out = Vec::new();
    let encoded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    encode_image_streaming(image, format, quality, &mut out, &encoded)?;
    Ok(out)
}

/// Encode into `out`, counting every byte the encoder flushes into `encoded`
/// (SPEC §8: the commit bar advances *during* the encode — the JPEG/PNG
/// encoders write incrementally, so a counting sink turns that into visible
/// progress instead of a bar sitting still for the length of a large encode).
pub fn encode_image_streaming(
    image: &DynamicImage,
    format: ImageFormat,
    quality: u8,
    out: &mut Vec<u8>,
    encoded: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> EditResult<()> {
    match format {
        ImageFormat::Jpeg => {
            let mut sink = ProgressSink { out, encoded };
            flatten_onto_white(image).write_with_encoder(JpegEncoder::new_with_quality(
                &mut sink,
                quality.clamp(1, 100),
            ))?;
        }
        ImageFormat::Png => {
            let mut sink = ProgressSink { out, encoded };
            image.write_with_encoder(PngEncoder::new_with_quality(
                &mut sink,
                png_compression_type(100), // max effort, always (SPEC §7)
                PngFilterType::Adaptive,
            ))?;
        }
        // Exotic formats need a seekable writer: encode to a cursor and count
        // the bytes in one go (no incremental progress for those).
        _ => {
            let mut cursor = Cursor::new(Vec::new());
            image.write_to(&mut cursor, format)?;
            let bytes = cursor.into_inner();
            out.extend_from_slice(&bytes);
            encoded.fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    Ok(())
}

/// A `Write` sink that accumulates bytes and counts them for progress.
struct ProgressSink<'a> {
    out: &'a mut Vec<u8>,
    encoded: &'a std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl std::io::Write for ProgressSink<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.out.extend_from_slice(buf);
        self.encoded
            .fetch_add(buf.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Target dimensions for the "More" fit-in-box presets (SPEC §3).
/// `long`/`short` are the activated box's two numbers.  With proportions
/// kept the image **shrinks** (never grows) into the box oriented to the
/// image's aspect; without, the spinners take the box's numbers exactly in
/// the image's orientation (a square base follows the landscape reading).
pub fn fit_preset_target(
    base_w: u32,
    base_h: u32,
    long: u32,
    short: u32,
    keep_proportions: bool,
) -> (u32, u32) {
    if base_w == 0 || base_h == 0 {
        return (base_w, base_h);
    }
    let exact = |v: u32| v.clamp(1, 20000);
    if !keep_proportions {
        return if base_w >= base_h {
            (exact(long), exact(short))
        } else {
            (exact(short), exact(long))
        };
    }
    let (bw, bh) = if base_w >= base_h {
        (long, short)
    } else {
        (short, long)
    };
    let scale = (f64::from(bw) / f64::from(base_w))
        .min(f64::from(bh) / f64::from(base_h))
        .min(1.0);
    let round = |v: f64| (v.round() as u32).clamp(1, 20000);
    (
        round(f64::from(base_w) * scale),
        round(f64::from(base_h) * scale),
    )
}

/// Humanized byte count for the estimated-size tile (SPEC §7): integer bytes
/// under 1 KiB, two decimals with binary units above — `789 bytes`,
/// `456.78 KiB`, `12.34 MiB`.
pub fn humanize_bytes(n: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let n = n as f64;
    if n < KIB {
        format!("{n:.0} bytes")
    } else if n < MIB {
        format!("{:.2} KiB", n / KIB)
    } else if n < GIB {
        format!("{:.2} MiB", n / MIB)
    } else {
        format!("{:.2} GiB", n / GIB)
    }
}

/// Predict the encoded file size (SPEC §7): proxy-encode a ≤384 px thumbnail
/// of `image` at the effective settings and scale the byte count back up by
/// the pixel ratio. Callers run this on the preview worker — a thumbnail
/// encode is a few milliseconds even for a 30-megapixel source. It is a
/// prediction, not the saved byte count: a profiled source's file
/// additionally carries its ICC profile (SPEC §4), which this does not add.
pub fn estimate_encoded_size(
    image: &DynamicImage,
    format: ImageFormat,
    quality: u32,
) -> Option<u64> {
    const MAX_EDGE: u32 = 384;
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let long_edge = w.max(h);
    let (tw, th) = if long_edge > MAX_EDGE {
        let scale = MAX_EDGE as f64 / long_edge as f64;
        (
            (w as f64 * scale).round().max(1.0) as u32,
            (h as f64 * scale).round().max(1.0) as u32,
        )
    } else {
        (w, h)
    };
    // Triangle (bilinear) is plenty for a content-complexity proxy — and
    // the cheap end of the filter ladder.
    let thumb = if (tw, th) == (w, h) {
        image.clone()
    } else {
        image.resize_exact(tw, th, FilterType::Triangle)
    };
    let bytes = encode_image(&thumb, format, quality.clamp(1, 100) as u8).ok()?;
    let thumb_px = u64::from(tw) * u64::from(th);
    let total_px = u64::from(w) * u64::from(h);
    Some((bytes.len() as u64 * total_px) / thumb_px)
}

/// Annex K standard luma quantization table (zigzag order). This is the same
/// base table the JPEG encoder scales by the quality-derived factor, which lets
/// us invert a stored table back to an approximate quality.
const STD_LUMA_QTABLE: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Find the first 8-bit luma (id 0) DQT table in a JPEG byte stream.
///
/// In entropy-coded data `0xFF` bytes are always stuffed or start a marker, so
/// scanning for `FF DB` is safe; we stop at SOS to be extra careful.
fn jpeg_luma_quant_table(bytes: &[u8]) -> Option<[u8; 64]> {
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i] == 0xFF {
            match bytes[i + 1] {
                0xDB => {
                    let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
                    let end = i + 2 + len;
                    if len < 65 || end > bytes.len() {
                        return None;
                    }
                    let mut p = i + 4;
                    while p < end {
                        let precision_and_id = bytes[p];
                        p += 1;
                        let precision = precision_and_id >> 4;
                        let id = precision_and_id & 0x0F;
                        let table_bytes = if precision == 1 { 128 } else { 64 };
                        if p + table_bytes > end {
                            break;
                        }
                        if precision == 0 && id == 0 {
                            let mut table = [0u8; 64];
                            table.copy_from_slice(&bytes[p..p + 64]);
                            return Some(table);
                        }
                        p += table_bytes;
                    }
                    return None;
                }
                0xDA => return None, // start of scan; no more tables
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Invert the libjpeg quality -> quantization-scale mapping.
fn quality_from_scale(scale: f64) -> u8 {
    let value = if scale >= 100.0 {
        (5000.0 / scale).round().clamp(1.0, 100.0)
    } else {
        ((200.0 - scale) / 2.0).round().clamp(1.0, 100.0)
    };
    value as u8
}

/// Estimate the compression quality of a JPEG from its quantization tables.
///
/// Returns `None` when no usable luma table can be found; callers should fall
/// back to a default.
pub fn jpeg_quality_from_bytes(bytes: &[u8]) -> Option<u8> {
    let table = jpeg_luma_quant_table(bytes)?;
    let actual: u64 = table.iter().map(|&v| u64::from(v)).sum();
    let standard: u64 = STD_LUMA_QTABLE.iter().map(|&v| u64::from(v)).sum();
    if actual == 0 || standard == 0 {
        return None;
    }
    let scale = 100.0 * (actual as f64) / (standard as f64);
    Some(quality_from_scale(scale))
}

/// Estimate a 1-100 compression effort from how well the source already
/// compressed.
///
/// PNG does not record its DEFLATE level, and re-encoding every candidate level
/// would be slow, so we instead read the achieved compression ratio and map it
/// onto the effort scale: a poorly compressed file maps low, a tightly
/// compressed file maps high. This is an approximation, not a recovered value.
pub fn png_effort_from_ratio(compressed_bytes: usize, raw_bytes: usize) -> u8 {
    if raw_bytes == 0 {
        return 50;
    }

    let ratio = (compressed_bytes as f64 / raw_bytes as f64).clamp(0.0, 1.0);
    // ratio 1.0 (no compression) -> effort 1; ratio 0.1 (tight) -> effort 100.
    let effort = 1.0 + (((1.0 - ratio) / 0.9) * 99.0).round();
    effort.clamp(1.0, 100.0) as u8
}

/// Clamp raw crop insets (spinner values, source pixels) against the source
/// dimensions (SPEC §3): each inset stays in `[0, max-1]` and opposing insets
/// are reduced so at least a 1×1 region survives. Returns
/// `(left, top, right, bottom)`.
pub fn clamped_crop_insets(
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, u32, u32) {
    let left = left.round().clamp(0.0, f64::from(max_w.saturating_sub(1))) as u32;
    let mut right = right.round().clamp(0.0, f64::from(max_w.saturating_sub(1))) as u32;
    let top = top.round().clamp(0.0, f64::from(max_h.saturating_sub(1))) as u32;
    let mut bottom = bottom
        .round()
        .clamp(0.0, f64::from(max_h.saturating_sub(1))) as u32;
    if u64::from(left) + u64::from(right) + 1 > u64::from(max_w) {
        right = max_w.saturating_sub(1) - left;
    }
    if u64::from(top) + u64::from(bottom) + 1 > u64::from(max_h) {
        bottom = max_h.saturating_sub(1) - top;
    }
    (left, top, right, bottom)
}

/// The pure maths of the pinch-zoom gesture (SPEC §6).
///
/// `GtkGestureZoom` emits the *cumulative* scale of the active pinch, while
/// the view wants a per-event factor to feed the zoom. This tracker holds the
/// baseline so each emission yields its delta; a new pinch resets it. Kept
/// GTK-free so the arithmetic can be unit-tested without a display.
#[derive(Debug, Default)]
pub struct PinchZoomTracker {
    last: f64,
}

impl PinchZoomTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// A new pinch began: the gesture's scale restarts at 1.
    pub fn begin(&mut self) {
        self.last = 1.0;
    }

    /// Consume a cumulative gesture scale, returning the delta to apply.
    pub fn scale(&mut self, scale: f64) -> f64 {
        let delta = if self.last > 0.0 {
            scale / self.last
        } else {
            1.0
        };
        self.last = scale;
        delta
    }
}

/// Reorder decoded RGBA pixels into the byte layout cairo's `ARgb32` surface
/// format expects (SPEC §8).
///
/// cairo stores `0xAARRGGBB` in *native* byte order, so on little-endian
/// machines the in-memory layout is B,G,R,A — not the R,G,B,A order the
/// `image` crate decodes to. Handing RGBA bytes straight to an `ARgb32`
/// surface swaps red and blue on screen. Big-endian native order is A,R,G,B;
/// both layouts are handled here so the helper is correct on any target.
pub fn rgba_to_cairo_argb32(rgba: &[u8]) -> Vec<u8> {
    rgba_to_cairo_argb32_managed(rgba, &|| false).expect("an unmanaged conversion never cancels")
}

/// The same reorder, polling `stopped` every 64K pixels so a superseded
/// worker winds down *inside* the loop (SPEC §8).  Returns `None` on
/// cancellation instead of a buffer.
pub fn rgba_to_cairo_argb32_managed(rgba: &[u8], stopped: &dyn Fn() -> bool) -> Option<Vec<u8>> {
    let little = cfg!(target_endian = "little");
    let (chunks, _remainder) = rgba.as_chunks::<4>();
    let mut out = Vec::with_capacity(rgba.len());
    for (i, px) in chunks.iter().enumerate() {
        if i & 0xFFFF == 0 && stopped() {
            return None;
        }
        if little {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        } else {
            out.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
        }
    }
    Some(out)
}

/// Cut `left`/`top`/`right`/`bottom` insets (source pixels) from the image,
/// keeping the region between them (SPEC §3). The remaining region must be at
/// least 1×1 pixels; anything larger is an error so a bad control value can
/// never slip through.
pub fn crop_image(
    image: &DynamicImage,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
) -> EditResult<DynamicImage> {
    let (w, h) = image.dimensions();
    if u64::from(left) + u64::from(right) + 1 > u64::from(w)
        || u64::from(top) + u64::from(bottom) + 1 > u64::from(h)
    {
        return Err("the cropped region must be at least 1×1 pixels".into());
    }
    Ok(image.crop_imm(left, top, w - left - right, h - top - bottom))
}

/// sRGB component (0.0–1.0, gamma-encoded) → linear light (IEC 61966-2-1).
///
/// Resampling must mix *light*, not gamma-encoded codes: averaging sRGB
/// values directly darkens midtones and shifts hues (SPEC §3 Resize).
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear light (0.0–1.0, clamped) → sRGB component (gamma-encoded).
fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Decode an RGBA buffer into premultiplied linear-light floats (SPEC §3
/// Resize): each RGB channel is sRGB-decoded and scaled by alpha, so the
/// resampler mixes light and transparent pixels contribute no color.
/// (`Enlargeable` — which `Rgba<T>: Pixel` needs — is not publicly
/// re-exported by the `image` crate, so this is a macro over both depths
/// rather than a generic function.)
macro_rules! premultiply_linear {
    ($rgba:expr, $scale:expr, $out:expr) => {
        for p in $rgba.pixels() {
            let a = f32::from(p[3]) / $scale;
            for ch in 0..3 {
                $out.push(srgb_to_linear(f32::from(p[ch]) / $scale) * a);
            }
            $out.push(a);
        }
    };
}

/// Resize to exactly the requested pixel dimensions.
///
/// The caller is responsible for preserving the aspect ratio when both fields
/// are linked; this function deliberately honours both values exactly.
///
/// **Color accuracy (SPEC §3 Resize):** the resampling filter mixes pixels in
/// *linear light* with *premultiplied alpha* — exactly what the `image` crate's
/// own `resize` documents it expects ("assumes alpha pre-multiplication …
/// typically assumes that the input is scene-linear light"). So for the 8/16-bit
/// RGB(A) sources this app loads (what PNG and JPEG decode to) the pixels are
/// decoded sRGB → linear, premultiplied by alpha, resampled with Lanczos3, then
/// unpremultiplied and re-encoded linear → sRGB at the source's bit depth.
/// That is what keeps 2:1 reductions of high-contrast edges from darkening and
/// stops transparent pixels' garbage RGB from bleeding into opaque ones.
/// Luma-only and float sources keep the plain `resize_exact` path (behaviour
/// unchanged for them); a 1:1 resize is the identity, byte for byte.
pub fn resize_image(image: &DynamicImage, width: u32, height: u32) -> EditResult<DynamicImage> {
    if width == 0 || height == 0 {
        return Err("Image dimensions must be greater than zero".into());
    }
    if image.width() == width && image.height() == height {
        // 1:1 is the identity — never round-trip pixels through the filter.
        return Ok(image.clone());
    }

    // (channels, 16-bit?) for the types that take the linear-light path.
    let (channels, deep) = match image.color() {
        ColorType::Rgb8 => (3, false),
        ColorType::Rgba8 => (4, false),
        ColorType::Rgb16 => (3, true),
        ColorType::Rgba16 => (4, true),
        _ => return Ok(image.resize_exact(width, height, FilterType::Lanczos3)),
    };

    // Decode to 8/16-bit RGBA, then to premultiplied linear-light floats.
    // Rgb sources arrive with alpha ≡ 1, so they filter as plain opaque
    // RGBA; the alpha column is dropped again when the output is re-packed.
    let (w, h) = image.dimensions();
    let mut linear = Vec::with_capacity((w * h) as usize * 4);
    if deep {
        premultiply_linear!(image.to_rgba16(), 65535.0, linear);
    } else {
        premultiply_linear!(image.to_rgba8(), 255.0, linear);
    }

    // Resample in linear light (Lanczos3), alpha included.
    let buf = ImageBuffer::<Rgba<f32>, Vec<f32>>::from_raw(w, h, linear).expect("dimensions fit");
    let resized = image::imageops::resize(&buf, width, height, FilterType::Lanczos3);

    // Unpremultiply, clamp, re-encode linear → sRGB at the source's depth.
    let mut out_raw: Vec<u8> = Vec::with_capacity((width * height) as usize * channels);
    let mut out_raw16: Vec<u16> = Vec::with_capacity((width * height) as usize * channels);
    for p in resized.pixels() {
        let a = p[3].clamp(0.0, 1.0);
        let mut px = [0.0f32; 4];
        if a > 0.0 {
            for ch in 0..3 {
                px[ch] = linear_to_srgb((p[ch] / a).clamp(0.0, 1.0));
            }
        }
        // a == 0: RGB stays 0 (no garbage under full transparency).
        px[3] = a;
        if deep {
            for v in px.iter().take(channels) {
                out_raw16.push((*v * 65535.0).round().clamp(0.0, 65535.0) as u16);
            }
        } else {
            for v in px.iter().take(channels) {
                out_raw.push((*v * 255.0).round().clamp(0.0, 255.0) as u8);
            }
        }
    }

    let out = match (image.color(), deep) {
        (ColorType::Rgb8, false) => {
            DynamicImage::ImageRgb8(ImageBuffer::from_raw(width, height, out_raw).expect("dims"))
        }
        (ColorType::Rgba8, false) => {
            DynamicImage::ImageRgba8(ImageBuffer::from_raw(width, height, out_raw).expect("dims"))
        }
        (ColorType::Rgb16, true) => {
            DynamicImage::ImageRgb16(ImageBuffer::from_raw(width, height, out_raw16).expect("dims"))
        }
        (ColorType::Rgba16, true) => DynamicImage::ImageRgba16(
            ImageBuffer::from_raw(width, height, out_raw16).expect("dims"),
        ),
        // Unreachable: `deep` is derived from the color type above.
        _ => unreachable!(),
    };
    Ok(out)
}

/// Resize honouring the source's color space (SPEC §3 Resize, wide-gamut
/// bullet). Profile-free sources take the byte-identical sRGB fast path
/// ([`resize_image`]); profiled sources are decoded through their own ICC
/// profile to 16-bit linear light *in the file's primaries*, filtered
/// premultiplied in f32, and re-encoded through the profile — so a Display P3
/// or Adobe RGB source resamples exactly as correctly as an sRGB one.
///
/// `stopped` is polled inside the profiled path's own per-pixel loops
/// (source unpack, premultiply, output conversion, repack — SPEC §8):
/// cancellation lands there, not only between stages.  The lcms2
/// decode/encode calls and the Lanczos3 resample itself are monolithic
/// library calls and run to completion — they bound cancellation latency.
pub fn resize_image_managed(
    image: &DynamicImage,
    width: u32,
    height: u32,
    color_space: &ImageColorSpace,
    stopped: &dyn Fn() -> bool,
) -> EditResult<DynamicImage> {
    if color_space.is_srgb() {
        return resize_image(image, width, height);
    }
    resize_image_profiled(image, width, height, color_space, stopped)
}

/// The profiled-source path behind [`resize_image_managed`]: same filter,
/// same premultiplied-linear-light semantics as [`resize_image`], but the
/// decode/encode pair belongs to the source's ICC profile (via lcms2) rather
/// than to the sRGB transfer function.
fn resize_image_profiled(
    image: &DynamicImage,
    width: u32,
    height: u32,
    cs: &ImageColorSpace,
    stopped: &dyn Fn() -> bool,
) -> EditResult<DynamicImage> {
    if width == 0 || height == 0 {
        return Err("Image dimensions must be greater than zero".into());
    }
    if image.width() == width && image.height() == height {
        // 1:1 is the identity — never round-trip pixels through the filter.
        return Ok(image.clone());
    }

    // (channels, 16-bit?) for the types that take the linear-light path.
    let (channels, deep) = match image.color() {
        ColorType::Rgb8 => (3, false),
        ColorType::Rgba8 => (4, false),
        ColorType::Rgb16 => (3, true),
        ColorType::Rgba16 => (4, true),
        _ => return Ok(image.resize_exact(width, height, FilterType::Lanczos3)),
    };

    let (w, h) = image.dimensions();
    // Split the source into packed RGB samples + alpha (Rgba sources arrive
    // with real alpha; Rgb sources get alpha ≡ 1, like the sRGB path).
    let mut rgb8: Vec<u8> = Vec::new();
    let mut rgb16: Vec<u16> = Vec::new();
    let mut alphas: Vec<u16> = Vec::with_capacity((w * h) as usize);
    if deep {
        for (i, p) in image.to_rgba16().pixels().enumerate() {
            if i & 0xFFFF == 0 && stopped() {
                return Err("cancelled".into());
            }
            rgb16.extend_from_slice(&[p[0], p[1], p[2]]);
            alphas.push(p[3]);
        }
    } else {
        for (i, p) in image.to_rgba8().pixels().enumerate() {
            if i & 0xFFFF == 0 && stopped() {
                return Err("cancelled".into());
            }
            rgb8.extend_from_slice(&[p[0], p[1], p[2]]);
            alphas.push(u16::from(p[3]));
        }
    }

    // lcms2: samples → 16-bit linear light in the file's own primaries.
    let mut linear = Vec::with_capacity(alphas.len() * 3);
    if deep {
        cs.decode_linear_u16(&rgb16, &mut linear);
    } else {
        cs.decode_linear_u8(&rgb8, &mut linear);
    }

    // Premultiply in f32 linear light, resample with Lanczos3 (alpha
    // included), exactly like the sRGB path.
    let mut premul = Vec::with_capacity(alphas.len() * 4);
    for (i, a) in alphas.iter().enumerate() {
        if i & 0xFFFF == 0 && stopped() {
            return Err("cancelled".into());
        }
        let af = f32::from(*a) / 65535.0;
        for ch in 0..3 {
            premul.push(f32::from(linear[i * 3 + ch]) / 65535.0 * af);
        }
        premul.push(af);
    }
    let buf = ImageBuffer::<Rgba<f32>, Vec<f32>>::from_raw(w, h, premul).expect("dimensions fit");
    let resized = image::imageops::resize(&buf, width, height, FilterType::Lanczos3);

    // Unpremultiply, clamp, back to 16-bit linear light (a == 0: RGB stays 0,
    // no garbage under full transparency).
    let out_pixels = (width * height) as usize;
    let mut out_linear = vec![0u16; out_pixels * 3];
    let mut out_alphas = vec![0u16; out_pixels];
    for (i, p) in resized.pixels().enumerate() {
        if i & 0xFFFF == 0 && stopped() {
            return Err("cancelled".into());
        }
        let a = p[3].clamp(0.0, 1.0);
        if a > 0.0 {
            for ch in 0..3 {
                out_linear[i * 3 + ch] = ((p[ch] / a).clamp(0.0, 1.0) * 65535.0).round() as u16;
            }
        }
        out_alphas[i] = (a * 65535.0).round() as u16;
    }

    // lcms2: linear light → samples in the file's profile, at the source's
    // bit depth.
    let mut out_rgb8: Vec<u8> = Vec::with_capacity(out_pixels * 3);
    let mut out_rgb16: Vec<u16> = Vec::with_capacity(out_pixels * 3);
    if deep {
        cs.encode_to_u16(&out_linear, &mut out_rgb16);
    } else {
        cs.encode_to_u8(&out_linear, &mut out_rgb8);
    }

    // Repack into the source's color type and depth.
    let out = if deep {
        let mut raw = vec![0u16; out_pixels * channels];
        for i in 0..out_pixels {
            if i & 0xFFFF == 0 && stopped() {
                return Err("cancelled".into());
            }
            for ch in 0..3 {
                raw[i * channels + ch] = out_rgb16[i * 3 + ch];
            }
            if channels == 4 {
                raw[i * channels + 3] = out_alphas[i];
            }
        }
        match image.color() {
            ColorType::Rgb16 => DynamicImage::ImageRgb16(
                ImageBuffer::from_raw(width, height, raw).expect("dimensions fit"),
            ),
            _ => DynamicImage::ImageRgba16(
                ImageBuffer::from_raw(width, height, raw).expect("dimensions fit"),
            ),
        }
    } else {
        let mut raw = vec![0u8; out_pixels * channels];
        for i in 0..out_pixels {
            if i & 0xFFFF == 0 && stopped() {
                return Err("cancelled".into());
            }
            for ch in 0..3 {
                raw[i * channels + ch] = out_rgb8[i * 3 + ch];
            }
            if channels == 4 {
                raw[i * channels + 3] = out_alphas[i] as u8;
            }
        }
        match image.color() {
            ColorType::Rgb8 => DynamicImage::ImageRgb8(
                ImageBuffer::from_raw(width, height, raw).expect("dimensions fit"),
            ),
            _ => DynamicImage::ImageRgba8(
                ImageBuffer::from_raw(width, height, raw).expect("dimensions fit"),
            ),
        }
    };
    Ok(out)
}

/// Rotate by a multiple of 90 degrees. Only 0/90/180/270 are meaningful;
/// anything else is an error so a bad control value can never slip through.
pub fn rotate_image(image: &DynamicImage, degrees: u32) -> EditResult<DynamicImage> {
    match degrees.rem_euclid(360) {
        0 => Ok(image.clone()),
        90 => Ok(image.rotate90()),
        180 => Ok(image.rotate180()),
        270 => Ok(image.rotate270()),
        _ => Err(format!("{degrees}° is not a multiple of 90°").into()),
    }
}

/// Flip the image horizontally and/or vertically.
pub fn flip_image(
    image: &DynamicImage,
    horizontal: bool,
    vertical: bool,
) -> EditResult<DynamicImage> {
    let mut out = image.clone();
    if horizontal {
        out = out.fliph();
    }
    if vertical {
        out = out.flipv();
    }
    Ok(out)
}

/// Map a 1–100 compression-effort slider value to the PNG encoder's 1–9
/// DEFLATE levels.
pub fn png_compression_type(effort: u8) -> CompressionType {
    let effort = effort.clamp(1, 100);
    // Round to the nearest supported DEFLATE level instead of truncating.
    let level = u8::try_from(((u16::from(effort - 1) * 8 + 49) / 99) + 1).unwrap_or(1);
    CompressionType::Level(level)
}

/// Save an image in the selected format and return the destination path.
///
/// When the format differs from the original file, the extension changes too.
pub fn save_converted_image(
    image: &DynamicImage,
    source_path: &Path,
    format: OutputFormat,
    quality_or_effort: u8,
) -> EditResult<PathBuf> {
    let destination = source_path.with_extension(format.extension());
    let file = File::create(&destination)?;
    let mut writer = BufWriter::new(file);

    match format {
        OutputFormat::Jpeg => {
            flatten_onto_white(image).write_with_encoder(JpegEncoder::new_with_quality(
                &mut writer,
                quality_or_effort.clamp(1, 100),
            ))?;
        }
        OutputFormat::Png => {
            image.write_with_encoder(PngEncoder::new_with_quality(
                &mut writer,
                png_compression_type(100), // max effort, always (SPEC §7)
                PngFilterType::Adaptive,
            ))?;
        }
    }

    writer.flush()?;
    Ok(destination)
}

/// Save an image while keeping its current file format.
pub fn save_in_original_format(image: &DynamicImage, path: &Path) -> EditResult<()> {
    let format = ImageFormat::from_path(path)?;
    image.save_with_format(path, format)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, Rgb, RgbImage, Rgba, RgbaImage};
    use std::fs;

    /// 64x32 RGBA: opaque red | half-transparent blue | fully transparent
    /// with garbage RGB under the alpha (what PNG files often carry).
    fn transparent_sample() -> DynamicImage {
        let img = RgbaImage::from_fn(64, 32, |x, _y| {
            if x < 32 {
                Rgba([255, 0, 0, 255])
            } else if x < 48 {
                Rgba([0, 0, 255, 128])
            } else {
                Rgba([7, 9, 11, 0])
            }
        });
        DynamicImage::ImageRgba8(img)
    }

    fn sample_image() -> DynamicImage {
        let image = RgbImage::from_fn(64, 32, |x, y| {
            Rgb([(x * 4) as u8, (y * 8) as u8, ((x + y) % 256) as u8])
        });
        DynamicImage::ImageRgb8(image)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("trimphoto-{name}"));
        fs::create_dir_all(&dir).expect("create temp directory");
        dir
    }

    #[test]
    fn clamped_crop_insets_keeps_a_one_pixel_region() {
        // 64-wide source, insets that overshoot: the right inset gives way.
        let (l, t, r, b) = clamped_crop_insets(10.0, 0.0, 60.0, 0.0, 64, 32);
        assert_eq!((l, t, r, b), (10, 0, 53, 0));
        assert_eq!(64 - l - r, 1);
    }

    #[test]
    fn clamped_crop_insets_pass_through_sane_values() {
        // Insets are integer pixels: values round (half away from zero).
        let (l, t, r, b) = clamped_crop_insets(4.0, 2.5, 6.4, 8.0, 64, 32);
        assert_eq!((l, t, r, b), (4, 3, 6, 8));
    }

    #[test]
    fn clamped_crop_insets_reject_negative_spin_values() {
        let (l, t, r, b) = clamped_crop_insets(-5.0, -1.0, 0.0, 0.0, 64, 32);
        assert_eq!((l, t, r, b), (0, 0, 0, 0));
    }

    #[test]
    fn pinch_tracker_emits_per_event_deltas() {
        let mut t = PinchZoomTracker::new();
        t.begin();
        // A pinch that doubles then halves: deltas must be the step factors.
        assert!((t.scale(1.2) - 1.2).abs() < 1e-9);
        assert!((t.scale(1.44) - 1.2).abs() < 1e-9);
        assert!((t.scale(0.96) - (2.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn pinch_tracker_resets_baseline_on_begin() {
        let mut t = PinchZoomTracker::new();
        t.begin();
        t.scale(2.0);
        t.begin(); // second pinch: scale restarts at 1
        assert!((t.scale(1.1) - 1.1).abs() < 1e-9);
    }

    #[test]
    fn pinch_tracker_survives_degenerate_scales() {
        let mut t = PinchZoomTracker::new();
        t.begin();
        assert_eq!(t.scale(0.0), 0.0 / 1.0);
        // last is 0 now; a following emission must not divide by zero.
        assert_eq!(t.scale(1.0), 1.0);
    }

    #[test]
    fn cairo_argb32_conversion_matches_native_byte_order() {
        // One pixel R,G,B,A = 17,34,51,68 in the image crate's order.
        let rgba = [0x11u8, 0x22, 0x33, 0x44];
        let out = rgba_to_cairo_argb32(&rgba);
        if cfg!(target_endian = "little") {
            // cairo ARgb32 on little-endian is B,G,R,A in memory.
            assert_eq!(out, [0x33, 0x22, 0x11, 0x44]);
        } else {
            // Big-endian native order is A,R,G,B.
            assert_eq!(out, [0x44, 0x11, 0x22, 0x33]);
        }
    }

    #[test]
    fn cairo_argb32_conversion_is_one_in_and_one_out_per_pixel() {
        let rgba: Vec<u8> = (0..64u32).map(|v| v as u8).collect();
        let out = rgba_to_cairo_argb32(&rgba);
        assert_eq!(out.len(), rgba.len());
        assert_eq!(out.chunks_exact(4).count(), rgba.chunks_exact(4).count());
    }

    #[test]
    fn crop_image_removes_exact_insets() {
        let image = sample_image(); // 64x32
        let cropped = crop_image(&image, 10, 5, 10, 5).expect("crop");
        assert_eq!(cropped.dimensions(), (44, 22));
    }

    #[test]
    fn crop_image_zero_insets_is_identity() {
        let image = sample_image();
        let cropped = crop_image(&image, 0, 0, 0, 0).expect("crop");
        assert_eq!(cropped.to_rgba8().into_raw(), image.to_rgba8().into_raw());
    }

    #[test]
    fn crop_image_rejects_regions_smaller_than_one_pixel() {
        let image = sample_image(); // 64x32
        assert!(crop_image(&image, 0, 0, 64, 0).is_err());
        assert!(crop_image(&image, 64, 0, 0, 0).is_err());
        assert!(crop_image(&image, 0, 32, 0, 0).is_err());
        // Exactly one pixel left is fine.
        assert_eq!(
            crop_image(&image, 0, 0, 63, 0).unwrap().dimensions(),
            (1, 32)
        );
    }

    #[test]
    fn resize_uses_exact_dimensions() {
        let image = sample_image();
        let resized = resize_image(&image, 17, 9).expect("resize");

        assert_eq!(resized.dimensions(), (17, 9));
    }

    #[test]
    fn resize_rejects_zero_dimensions() {
        let image = sample_image();
        assert!(resize_image(&image, 0, 10).is_err());
        assert!(resize_image(&image, 10, 0).is_err());
    }

    #[test]
    fn srgb_linear_conversion_roundtrips_every_u8_code() {
        // The decode→encode pair must be lossless on the 8-bit grid, or flat
        // colors would drift by ±1 on every resize.
        for v in 0u16..=255 {
            let c = f32::from(v) / 255.0;
            let back = (linear_to_srgb(srgb_to_linear(c)) * 255.0).round() as u16;
            assert_eq!(back, v, "sRGB code {v} did not round-trip");
        }
    }

    #[test]
    fn srgb_linear_known_values() {
        assert_eq!(srgb_to_linear(0.0), 0.0);
        assert!((srgb_to_linear(1.0) - 1.0).abs() < 1e-6);
        // 128/255 sRGB ≈ 0.2158 linear light (the gamma curve is the point).
        assert!((srgb_to_linear(128.0 / 255.0) - 0.2158).abs() < 1e-3);
        // Linear 0.5 re-encodes to ≈ 188/255 sRGB — the mid-grey of light,
        // versus the ≈ 128 you get by averaging sRGB codes directly.
        assert!((linear_to_srgb(0.5) * 255.0 - 187.5).abs() < 0.6);
    }

    #[test]
    fn resize_blends_in_linear_light_not_gamma_space() {
        // A 1-px black/white checkerboard downscaled 16:1: every output pixel
        // averages an exactly 50/50 mix of black and white *light*. In linear
        // light that mix re-encodes to sRGB ≈ 188; averaging the gamma-encoded
        // codes (the old behaviour) would give ≈ 128 — the classic darkening
        // artefact SPEC §3 Resize forbids. Mirror-symmetric taps make the mix
        // exact, so every pixel — edges included — lands near 188.
        let img = RgbaImage::from_fn(256, 256, |x, y| {
            let v = if (x + y) % 2 == 0 { 0 } else { 255 };
            Rgba([v, v, v, 255])
        });
        let out = resize_image(&DynamicImage::ImageRgba8(img), 16, 16).expect("resize");
        let rgba = out.to_rgba8();
        for y in 0..16 {
            for x in 0..16 {
                let p = rgba.get_pixel(x, y).0;
                assert!(
                    (180..=195).contains(&p[0]),
                    "pixel ({x},{y}) = {p:?}: not the linear-light mix (~188); \
                     ~128 means gamma-space filtering regressed"
                );
                assert_eq!((p[1], p[2], p[3]), (p[0], p[0], 255), "grey, opaque: {p:?}");
            }
        }
    }

    #[test]
    fn resize_premultiplies_alpha_so_transparent_garbage_cannot_bleed() {
        // Left half opaque red; right half fully transparent carrying the
        // white garbage RGB that PNG files often store under alpha. Filtering
        // must be premultiplied: the transparent half contributes no color,
        // and the boundary keeps pure red at a blended alpha.
        let img = RgbaImage::from_fn(16, 16, |x, _y| {
            if x < 8 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([255, 255, 255, 0])
            }
        });
        let out = resize_image(&DynamicImage::ImageRgba8(img), 8, 8).expect("resize");
        let rgba = out.to_rgba8();

        // Boundary column (source x ≈ 6.5): red + transparent mix. The
        // premultiplied filter keeps the RGB pure red (no white garbage) and
        // the alpha blends — Lanczos concentrates its weight on the opaque
        // side, so it lands high but strictly below opaque.
        for y in 2..6 {
            let p = rgba.get_pixel(3, y).0;
            assert!(p[0] > 240 && p[1] < 20 && p[2] < 20, "boundary red: {p:?}");
            assert!(p[3] >= 180 && p[3] < 255, "boundary alpha: {p:?}");
        }
        // Fully transparent column: stays exactly zero — no white garbage.
        for y in 0..8 {
            let p = rgba.get_pixel(7, y).0;
            assert_eq!((p[0], p[1], p[2], p[3]), (0, 0, 0, 0), "transparent: {p:?}");
        }
    }

    #[test]
    fn resize_preserves_bit_depth() {
        // 16-bit source in, 16-bit source out, values intact.
        let img16 = ImageBuffer::<Rgba<u16>, Vec<u16>>::from_fn(8, 8, |_x, _y| {
            Rgba([32768, 16384, 49152, 65535])
        });
        let out = resize_image(&DynamicImage::ImageRgba16(img16), 4, 4).expect("resize");
        assert_eq!(out.color(), ColorType::Rgba16);
        let p = out.to_rgba16().get_pixel(2, 2).0;
        for (got, want) in p.iter().zip([32768u16, 16384, 49152, 65535]) {
            assert!(got.abs_diff(want) <= 2, "{got} vs {want}");
        }
        let img =
            ImageBuffer::<Rgb<u16>, Vec<u16>>::from_fn(8, 8, |_x, _y| Rgb([1000, 2000, 3000]));
        let out = resize_image(&DynamicImage::ImageRgb16(img), 4, 4).expect("resize");
        assert_eq!(out.color(), ColorType::Rgb16);
        let p = out.to_rgb16().get_pixel(2, 2).0;
        assert_eq!(p, [1000, 2000, 3000]);
    }

    #[test]
    fn resize_to_same_dimensions_is_byte_identical() {
        // 1:1 must never round-trip pixels through the filter (SPEC §3).
        let image = sample_image();
        let out = resize_image(&image, 64, 32).expect("identity resize");
        assert_eq!(out.to_rgb8().into_raw(), image.to_rgb8().into_raw());
    }

    #[test]
    fn rotate_by_quarter_turns_swaps_and_preserves_dimensions() {
        let image = sample_image(); // 64x32
        assert_eq!(rotate_image(&image, 0).unwrap().dimensions(), (64, 32));
        assert_eq!(rotate_image(&image, 90).unwrap().dimensions(), (32, 64));
        assert_eq!(rotate_image(&image, 180).unwrap().dimensions(), (64, 32));
        assert_eq!(rotate_image(&image, 270).unwrap().dimensions(), (32, 64));
        // 360 wraps to 0; non-multiples are rejected.
        assert_eq!(rotate_image(&image, 360).unwrap().dimensions(), (64, 32));
        assert!(rotate_image(&image, 45).is_err());
    }

    #[test]
    fn flip_is_an_involution_and_preserves_dimensions() {
        let image = sample_image();
        let once = flip_image(&image, true, false).unwrap();
        let twice = flip_image(&once, true, false).unwrap();
        assert_eq!(twice.dimensions(), image.dimensions());
        assert_eq!(twice.to_rgba8().into_raw(), image.to_rgba8().into_raw());

        let vertical = flip_image(&image, false, true).unwrap();
        assert_eq!(vertical.dimensions(), image.dimensions());
        let both = flip_image(&image, true, true).unwrap();
        assert_eq!(both.dimensions(), image.dimensions());
    }

    #[test]
    fn rotate_then_resize_composes() {
        let image = sample_image();
        let rotated = rotate_image(&image, 90).unwrap();
        let resized = resize_image(&rotated, 16, 8).unwrap();
        assert_eq!(resized.dimensions(), (16, 8));
    }

    #[test]
    fn png_effort_maps_to_supported_deflate_levels() {
        assert_eq!(png_compression_type(1), CompressionType::Level(1));
        assert_eq!(png_compression_type(50), CompressionType::Level(5));
        assert_eq!(png_compression_type(100), CompressionType::Level(9));
    }

    #[test]
    fn conversion_changes_extension_and_writes_valid_images() {
        let dir = temp_dir("conversion");
        let source = dir.join("photo.tiff");
        sample_image().save(&source).expect("save source");

        let jpeg = save_converted_image(&sample_image(), &source, OutputFormat::Jpeg, 80)
            .expect("save jpeg");
        let png = save_converted_image(&sample_image(), &source, OutputFormat::Png, 20)
            .expect("save png");

        assert_eq!(jpeg.extension().unwrap(), "jpg");
        assert_eq!(png.extension().unwrap(), "png");
        assert_eq!(load_image(&jpeg).expect("load jpeg").dimensions(), (64, 32));
        assert_eq!(load_image(&png).expect("load png").dimensions(), (64, 32));

        fs::remove_dir_all(&dir).expect("remove temp directory");
    }

    #[test]
    fn resize_then_save_preserves_original_format() {
        let dir = temp_dir("resize");
        let path = dir.join("picture.png");
        sample_image().save(&path).expect("save source");

        let resized = resize_image(&load_image(&path).expect("load"), 32, 16).expect("resize");
        save_in_original_format(&resized, &path).expect("save resized");

        let saved = load_image(&path).expect("load resized");
        assert_eq!(saved.dimensions(), (32, 16));

        fs::remove_dir_all(&dir).expect("remove temp directory");
    }

    #[test]
    fn jpeg_quality_detection_matches_encoded_quality() {
        for quality in [20u8, 50, 80, 95] {
            let bytes = encode_image(&sample_image(), ImageFormat::Jpeg, quality).expect("encode");
            let detected = jpeg_quality_from_bytes(&bytes).expect("detect");
            assert!(
                detected.abs_diff(quality) <= 6,
                "quality {quality} detected as {detected}"
            );
        }
    }

    #[test]
    fn resize_preserves_transparency() {
        let image = transparent_sample();
        let resized = resize_image(&image, 32, 16).expect("resize");
        let rgba = resized.to_rgba8();

        // Opaque red stays opaque red.
        let p = rgba.get_pixel(8, 8).0;
        assert!(
            p[3] > 250 && p[0] > 250 && p[1] < 8 && p[2] < 8,
            "red: {p:?}"
        );
        // Semi-transparent blue keeps its alpha and hue.
        let p = rgba.get_pixel(20, 8).0;
        assert!(
            (110..=146).contains(&p[3]) && p[2] > 200,
            "semi-transparent blue: {p:?}"
        );
        // Fully transparent stays fully transparent.
        let p = rgba.get_pixel(30, 8).0;
        assert_eq!(p[3], 0, "transparent: {p:?}");
    }

    #[test]
    fn rotate_and_flip_preserve_transparency_exactly() {
        let image = transparent_sample();
        let orig = image.to_rgba8();

        // rotate90 maps (x, y) -> (h-1-y, x) into a (32, 64) buffer.
        let rotated = rotate_image(&image, 90).expect("rotate").to_rgba8();
        for y in 0..32 {
            for x in 0..64 {
                assert_eq!(rotated.get_pixel(31 - y, x), orig.get_pixel(x, y));
            }
        }

        let flipped = flip_image(&image, true, true).expect("flip").to_rgba8();
        for y in 0..32 {
            for x in 0..64 {
                assert_eq!(flipped.get_pixel(63 - x, 31 - y), orig.get_pixel(x, y));
            }
        }
    }

    #[test]
    fn png_roundtrip_preserves_transparency() {
        let image = transparent_sample();
        let bytes = encode_image(&image, ImageFormat::Png, 50).expect("encode png");
        let (decoded, format) = load_image_from_bytes(&bytes).expect("decode");
        assert_eq!(format, ImageFormat::Png);
        // PNG is lossless: pixels must come back byte-identical.
        assert_eq!(decoded.to_rgba8().into_raw(), image.to_rgba8().into_raw());
    }

    #[test]
    fn jpeg_conversion_composites_transparency_onto_white() {
        let image = transparent_sample();
        let bytes = encode_image(&image, ImageFormat::Jpeg, 95).expect("encode jpeg");
        let (decoded, _) = load_image_from_bytes(&bytes).expect("decode");
        let rgb = decoded.to_rgb8();

        // The transparent region becomes white, not the black garbage its
        // raw RGB carries under the alpha.
        let p = rgb.get_pixel(60, 16).0;
        assert!(p[0] > 240 && p[1] > 240 && p[2] > 240, "transparent: {p:?}");
        // Semi-transparent blue composites over white.
        let p = rgb.get_pixel(40, 16).0;
        assert!(
            p[2] > 200 && p[0] > 90 && p[0] < 165,
            "semi-transparent: {p:?}"
        );
        // Opaque red survives the conversion.
        let p = rgb.get_pixel(8, 16).0;
        assert!(p[0] > 240 && p[1] < 20 && p[2] < 20, "red: {p:?}");
    }

    #[test]
    fn resize_preserves_flat_colors() {
        // Three flat patches; Lanczos3 must not shift or swap channels in
        // patch interiors (edge mixing is a known, deferred concern).
        let img = RgbaImage::from_fn(96, 32, |x, _y| {
            if x < 32 {
                Rgba([200, 30, 30, 255])
            } else if x < 64 {
                Rgba([30, 200, 30, 255])
            } else {
                Rgba([30, 30, 200, 255])
            }
        });
        let image = DynamicImage::ImageRgba8(img);
        let resized = resize_image(&image, 48, 16).expect("resize");
        let rgba = resized.to_rgba8();

        let red = rgba.get_pixel(8, 8).0;
        assert!(red[0] > 190 && red[1] < 40 && red[2] < 40, "red: {red:?}");
        let green = rgba.get_pixel(24, 8).0;
        assert!(
            green[1] > 190 && green[0] < 40 && green[2] < 40,
            "green: {green:?}"
        );
        let blue = rgba.get_pixel(40, 8).0;
        assert!(
            blue[2] > 190 && blue[0] < 40 && blue[1] < 40,
            "blue: {blue:?}"
        );
    }

    #[test]
    fn rotate_and_flip_preserve_colors_exactly() {
        let image = sample_image();
        let orig = image.to_rgba8();

        let rotated = rotate_image(&image, 90).expect("rotate").to_rgba8();
        for y in 0..32 {
            for x in 0..64 {
                assert_eq!(rotated.get_pixel(31 - y, x), orig.get_pixel(x, y));
            }
        }

        let flipped = flip_image(&image, false, true).expect("flip").to_rgba8();
        for y in 0..32 {
            for x in 0..64 {
                assert_eq!(flipped.get_pixel(x, 31 - y), orig.get_pixel(x, y));
            }
        }
    }

    #[test]
    fn png_effort_ratio_is_monotonic_and_in_range() {
        let raw = 1000;
        let loose = png_effort_from_ratio(800, raw);
        let tight = png_effort_from_ratio(100, raw);

        assert!(tight > loose, "tighter compression should map higher");
        assert!((1..=100).contains(&loose));
        assert!((1..=100).contains(&tight));
        assert_eq!(png_effort_from_ratio(500, 0), 50);
    }

    #[test]
    fn humanize_bytes_matches_the_tile_format() {
        assert_eq!(humanize_bytes(0), "0 bytes");
        assert_eq!(humanize_bytes(789), "789 bytes");
        assert_eq!(humanize_bytes(1023), "1023 bytes");
        assert_eq!(humanize_bytes(1024), "1.00 KiB");
        assert_eq!(humanize_bytes(467_743), "456.78 KiB");
        assert_eq!(humanize_bytes(12_939_428), "12.34 MiB");
        assert_eq!(humanize_bytes(3_221_225_472), "3.00 GiB");
    }

    #[test]
    fn estimated_size_tracks_quality_and_stays_in_the_right_order() {
        // A smooth two-axis gradient: content a JPEG spends bytes on, without
        // fine detail the thumbnail would smooth away.
        let img = DynamicImage::ImageRgba8(ImageBuffer::from_fn(1024, 1024, |x, y| {
            Rgba([(x / 4) as u8, (y / 4) as u8, ((x + y) / 8) as u8, 255])
        }));
        let low = estimate_encoded_size(&img, ImageFormat::Jpeg, 10).expect("estimate");
        let high = estimate_encoded_size(&img, ImageFormat::Jpeg, 90).expect("estimate");
        assert!(low < high, "q10 ({low}) must be smaller than q90 ({high})");
        // Sanity against the real encode of the same image: same order of
        // magnitude (the proxy is a prediction, SPEC §7).
        let actual = encode_image(&img, ImageFormat::Jpeg, 90).unwrap().len() as u64;
        let ratio = high as f64 / actual as f64;
        assert!(
            (0.25..4.0).contains(&ratio),
            "estimate {high} vs actual {actual} (ratio {ratio})"
        );
        // Small images are encoded exactly — no scaling involved.
        let small = DynamicImage::ImageRgba8(ImageBuffer::from_fn(64, 64, |x, y| {
            Rgba([(x * 4) as u8, (y * 4) as u8, 128, 255])
        }));
        let est = estimate_encoded_size(&small, ImageFormat::Jpeg, 90).expect("estimate");
        let real = encode_image(&small, ImageFormat::Jpeg, 90).unwrap().len() as u64;
        assert_eq!(est, real, "small-image estimate is the exact encode");
    }

    #[test]
    fn fit_preset_targets_follow_the_spec_matrix() {
        use super::fit_preset_target as f;
        // proportions off: the exact box, in the image's orientation
        assert_eq!(f(3000, 2000, 640, 480, false), (640, 480));
        assert_eq!(f(2000, 3000, 640, 480, false), (480, 640));
        assert_eq!(f(1000, 1000, 640, 480, false), (640, 480));
        // proportions on: shrink-only fit into the oriented box
        assert_eq!(f(3000, 2000, 640, 480, true), (640, 427));
        assert_eq!(f(2000, 3000, 640, 480, true), (427, 640));
        assert_eq!(f(1000, 1000, 640, 480, true), (480, 480));
        // already inside the box: untouched with proportions on
        assert_eq!(f(400, 300, 640, 480, true), (400, 300));
        // …but the exact box still applies with proportions off
        assert_eq!(f(400, 300, 640, 480, false), (640, 480));
    }

    #[test]
    fn managed_argb32_conversion_honours_cancellation() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let rgba = vec![7u8; 4 * 200_000];
        let checks = AtomicUsize::new(0);
        let out =
            rgba_to_cairo_argb32_managed(&rgba, &|| checks.fetch_add(1, Ordering::Relaxed) >= 1);
        assert!(out.is_none(), "a cancelled conversion returns no buffer");
        assert!(checks.load(Ordering::Relaxed) >= 1);
        // The unmanaged path still converts everything.
        assert_eq!(rgba_to_cairo_argb32(&rgba).len(), rgba.len());
        let never = rgba_to_cairo_argb32_managed(&rgba, &|| false).expect("not cancelled");
        assert_eq!(never.len(), rgba.len());
    }
}
