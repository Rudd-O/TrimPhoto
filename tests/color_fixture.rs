//! End-to-end color-fixture tests (SPEC §2/§3/§4/§8) — everything synthetic.
//!
//! A Display P3 profile is built with lcms2 and a wide-gamut patch image is
//! encoded into real JPEG/PNG containers with the profile embedded — exactly
//! the files the app's save path produces — then run through the whole
//! pipeline the UI uses: detect → decode → managed resize → display-referred
//! preview → save → re-detect. No real user files, no display server, so the
//! suite runs under plain `cargo test` (and in the RPM's `%check`).
//!
//! Every test carries at least one assertion that fails loudly if color
//! management regressed to a pass-through: detection must report the profile,
//! the preview must move wide-gamut content while holding neutrals, file-space
//! pixels must survive lossless saves byte-exactly, and 16-bit depth must not
//! be downcast.

use image::{ColorType, DynamicImage, GenericImageView, ImageBuffer, ImageFormat, Rgba};
use lcms2::{Profile, ToneCurve, cmsCIExyY, cmsCIExyYTRIPLE, cmsToneCurvePtrs};
use trimphoto::color::{
    ImageColorSpace, Source, embed_color_profile, embed_jpeg_icc, embed_png_iccp,
};
use trimphoto::editing::{encode_image, load_image_from_bytes, resize_image_managed};

// --------------------------------------------------------------------------
// Fixture construction
// --------------------------------------------------------------------------

/// The sRGB transfer curve, tabulated on a uniform grid (what Display P3 uses
/// as its TRC).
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

/// A Display P3 profile: DCI-P3 primaries, D65 white, sRGB transfer curve.
/// Built with lcms2 here, independently of `src/color.rs`'s own helpers.
fn display_p3_profile() -> Vec<u8> {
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
    let curve = ToneCurve::tabulated(&srgb_curve_table()).expect("sRGB curve");
    let curves = cmsToneCurvePtrs {
        red: curve.as_raw(),
        green: curve.as_raw(),
        blue: curve.as_raw(),
    };
    let p = Profile::rgb(&white, &primaries, &curves).expect("P3 profile");
    // lcms2 takes ownership of the curves handed to it.
    std::mem::forget(curve);
    p.save_to_memory()
}

/// 64×64 opaque RGBA with four 16-px-wide patches, in Display P3 encoding:
/// a saturated warm red, pure red, mid grey, and pure green. The warm patch
/// is the discriminator — color management moves it measurably
/// (≈ (200,50,50) → (218,24,40) through P3→sRGB), while the grey must not
/// move at all.
fn patch_image() -> DynamicImage {
    DynamicImage::ImageRgba8(ImageBuffer::from_fn(64, 64, |x, _| {
        let (r, g, b) = match x / 16 {
            0 => (200, 50, 50),
            1 => (255, 0, 0),
            2 => (128, 128, 128),
            _ => (0, 255, 0),
        };
        Rgba([r, g, b, 255])
    }))
}

/// The same patches at 16-bit depth (8-bit codes scaled by 257).
fn patch_image_16() -> DynamicImage {
    DynamicImage::ImageRgba16(ImageBuffer::from_fn(64, 64, |x, _| {
        let (r, g, b) = match x / 16 {
            0 => (200, 50, 50),
            1 => (255, 0, 0),
            2 => (128, 128, 128),
            _ => (0, 255, 0),
        };
        Rgba([r as u16 * 257, g as u16 * 257, b as u16 * 257, u16::MAX])
    }))
}

/// A real JPEG of `img` with `profile` embedded — what the app's save path
/// writes for a profiled JPEG source.
fn fixture_jpeg(profile: &[u8], img: &DynamicImage) -> Vec<u8> {
    let plain = encode_image(img, ImageFormat::Jpeg, 95).expect("encode jpeg");
    embed_jpeg_icc(&plain, profile)
}

/// A real PNG of `img` with `profile` embedded — what the app's save path
/// writes for a profiled PNG source.
fn fixture_png(profile: &[u8], img: &DynamicImage) -> Vec<u8> {
    let plain = encode_image(img, ImageFormat::Png, 90).expect("encode png");
    embed_png_iccp(&plain, profile)
}

/// A real JPEG tagged `EXIF ColorSpace = 2` (Adobe RGB, 1998) with **no**
/// ICC profile — the fallback-detection case.
fn exif_adobe_rgb_jpeg(img: &DynamicImage) -> Vec<u8> {
    let plain = encode_image(img, ImageFormat::Jpeg, 95).expect("encode jpeg");
    // TIFF header (little-endian) with one IFD0 entry: ColorSpace (0xA001),
    // SHORT, count 1, value 2 (Adobe RGB).
    let mut tiff = vec![b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00];
    tiff.extend_from_slice(&1u16.to_le_bytes()); // one entry
    tiff.extend_from_slice(&0xA001u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_le_bytes()); // count
    tiff.extend_from_slice(&2u16.to_le_bytes()); // value: Adobe RGB
    tiff.extend_from_slice(&0u16.to_le_bytes()); // next-IFD offset: none
    let mut seg = vec![0xFF, 0xE1];
    seg.extend_from_slice(&((6 + tiff.len()) as u16).to_be_bytes());
    seg.extend_from_slice(b"Exif\0\0");
    seg.extend_from_slice(&tiff);
    let mut out = Vec::with_capacity(plain.len() + seg.len());
    out.extend_from_slice(&plain[..2]); // SOI
    out.extend_from_slice(&seg);
    out.extend_from_slice(&plain[2..]);
    out
}

/// Byte-exact pixel equality (at the depth each image natively has).
fn assert_pixels_eq(a: &DynamicImage, b: &DynamicImage, what: &str) {
    assert_eq!(a.dimensions(), b.dimensions(), "{what}: dimensions");
    assert_eq!(a.color(), b.color(), "{what}: color type");
    match a.color() {
        ColorType::Rgba16 => assert_eq!(
            a.to_rgba16().into_raw(),
            b.to_rgba16().into_raw(),
            "{what}: pixels"
        ),
        _ => assert_eq!(
            a.to_rgba8().into_raw(),
            b.to_rgba8().into_raw(),
            "{what}: pixels"
        ),
    }
}

// --------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------

/// The whole JPEG loop: detection, managed resize, display-referred preview,
/// profile-preserving save, re-detection — with the sRGB fast path as the
/// contrast case.
#[test]
fn jpeg_fixture_runs_the_whole_pipeline() {
    let profile = display_p3_profile();
    let img = patch_image();
    let jpeg = fixture_jpeg(&profile, &img);

    // §2: the file is profiled, carrying exactly our profile.
    let cs = ImageColorSpace::detect(&jpeg, ImageFormat::Jpeg);
    assert!(!cs.is_srgb());
    assert_eq!(cs.source(), Source::Icc);
    assert_eq!(cs.profile_bytes(), Some(profile.as_slice()));

    // §3: managed resize honours the file's color space.
    let (decoded, fmt) = load_image_from_bytes(&jpeg).expect("decode");
    assert_eq!(fmt, ImageFormat::Jpeg);
    let resized = resize_image_managed(&decoded, 32, 32, &cs, &|| false).expect("resize");
    assert_eq!(resized.dimensions(), (32, 32));
    // Flat patches stay flat through the 2:1 reduction (JPEG q95 noise aside).
    let grey = resized.get_pixel(20, 16);
    assert!(
        grey[0].abs_diff(128) <= 3 && grey[1].abs_diff(128) <= 3 && grey[2].abs_diff(128) <= 3,
        "grey patch drifted through resize: {grey:?}"
    );

    // §8: the display-referred preview moves wide-gamut content …
    let shown = cs.display_referred(&resized).expect("display-referred");
    let file_a = resized.get_pixel(4, 16);
    let shown_a = shown.get_pixel(4, 16);
    let shift = u32::from(file_a[0].abs_diff(shown_a[0]))
        + u32::from(file_a[1].abs_diff(shown_a[1]))
        + u32::from(file_a[2].abs_diff(shown_a[2]));
    assert!(
        shift >= 8,
        "wide-gamut patch must move under display conversion: {file_a:?} → {shown_a:?}"
    );
    // … while neutrals hold.
    let file_c = resized.get_pixel(20, 16);
    let shown_c = shown.get_pixel(20, 16);
    assert!(
        file_c[0].abs_diff(shown_c[0]) <= 2
            && file_c[1].abs_diff(shown_c[1]) <= 2
            && file_c[2].abs_diff(shown_c[2]) <= 2,
        "neutrals must not move: {file_c:?} → {shown_c:?}"
    );

    // §4: save re-embeds the profile; the saved file re-detects with the
    // exact same profile bytes.
    let saved = encode_image(&resized, ImageFormat::Jpeg, 95).expect("encode save");
    let saved = embed_color_profile(&saved, ImageFormat::Jpeg, &cs);
    let cs2 = ImageColorSpace::detect(&saved, ImageFormat::Jpeg);
    assert!(!cs2.is_srgb());
    assert_eq!(cs2.source(), Source::Icc);
    assert_eq!(cs2.profile_bytes(), Some(profile.as_slice()));

    // Contrast: the same pixels without the profile are assumed sRGB — the
    // fixture's embedded profile is exactly what makes it profiled.
    let plain = encode_image(&resized, ImageFormat::Jpeg, 95).expect("encode plain");
    let cs3 = ImageColorSpace::detect(&plain, ImageFormat::Jpeg);
    assert!(cs3.is_srgb());
    assert_eq!(cs3.source(), Source::AssumedSrgb);
    assert!(cs3.profile_bytes().is_none());
}

/// The whole PNG loop, where losslessness lets the assertions be exact:
/// file-space pixels survive decode and save byte-for-byte, and 16-bit depth
/// is preserved through the entire pipeline.
#[test]
fn png_fixture_is_lossless_in_file_space_end_to_end() {
    let profile = display_p3_profile();
    let img = patch_image();
    let png = fixture_png(&profile, &img);

    let cs = ImageColorSpace::detect(&png, ImageFormat::Png);
    assert_eq!(cs.source(), Source::Icc);
    assert_eq!(cs.profile_bytes(), Some(profile.as_slice()));

    // PNG is lossless and the pipeline never gamut-shifts file-space pixels:
    // decode(fixture) == the original image, byte for byte.
    let (decoded, _) = load_image_from_bytes(&png).expect("decode");
    assert_pixels_eq(&decoded, &img, "PNG decode");

    // Managed resize keeps dimensions and flat colors. 2:1 (not 4:1) on
    // purpose: Lanczos3's support is ±3 source pixels per scale step, so at
    // 4:1 every output pixel straddles patch boundaries — at 2:1 the grey
    // patch's sample window lies entirely inside it, and a constant input
    // through a normalised filter is exact.
    let resized = resize_image_managed(&decoded, 32, 32, &cs, &|| false).expect("resize");
    assert_eq!(resized.dimensions(), (32, 32));
    let grey = resized.get_pixel(20, 16);
    assert!(
        grey[0].abs_diff(128) <= 1 && grey[1].abs_diff(128) <= 1 && grey[2].abs_diff(128) <= 1,
        "flat grey drifted through managed resize: {grey:?}"
    );

    // §4: save round trip — profile re-embedded, pixels exact.
    let saved = encode_image(&resized, ImageFormat::Png, 90).expect("encode save");
    let saved = embed_color_profile(&saved, ImageFormat::Png, &cs);
    let cs2 = ImageColorSpace::detect(&saved, ImageFormat::Png);
    assert_eq!(cs2.profile_bytes(), Some(profile.as_slice()));
    let (decoded2, _) = load_image_from_bytes(&saved).expect("decode saved");
    assert_pixels_eq(&decoded2, &resized, "PNG save round trip");

    // 16-bit depth survives the whole loop: detect → resize → save → decode.
    let img16 = patch_image_16();
    let png16 = fixture_png(&profile, &img16);
    let cs16 = ImageColorSpace::detect(&png16, ImageFormat::Png);
    assert_eq!(cs16.source(), Source::Icc);
    let (decoded16, _) = load_image_from_bytes(&png16).expect("decode 16-bit");
    assert_eq!(decoded16.color(), ColorType::Rgba16, "16-bit PNG decoded");
    let resized16 =
        resize_image_managed(&decoded16, 32, 32, &cs16, &|| false).expect("resize 16-bit");
    assert_eq!(
        resized16.color(),
        ColorType::Rgba16,
        "managed resize must not downcast depth"
    );
    let resized16_img = resized16.to_rgba16();
    let grey16 = resized16_img.get_pixel(20, 16);
    assert!(
        grey16[0].abs_diff(128 * 257) <= 257 && grey16[1].abs_diff(128 * 257) <= 257,
        "16-bit grey drifted: {grey16:?}"
    );
    let saved16 = encode_image(&resized16, ImageFormat::Png, 90).expect("encode save 16");
    let saved16 = embed_color_profile(&saved16, ImageFormat::Png, &cs16);
    let (decoded16b, _) = load_image_from_bytes(&saved16).expect("decode saved 16-bit");
    assert_eq!(decoded16b.color(), ColorType::Rgba16);
    assert_pixels_eq(&decoded16b, &resized16, "16-bit save round trip");
}

/// The transfer-function fingerprint: the very same black/white checkerboard
/// that lands on the sRGB midtone (≈188) through the fast path must land on
/// the gamma-2.2 midtone (≈186) through the Adobe RGB managed path — and
/// nowhere near the ≈128 gamma-space averaging would give. This is the
/// assertion that fails if the managed path quietly degrades to "treat
/// everything as sRGB", which no other assertion here could catch: flat
/// colors and 0/255 endpoints are TRC-invariant, so only a midtone edge
/// betrays the wrong transfer function.
#[test]
fn adobe_rgb_resize_lands_on_the_gamma_2_2_midtone() {
    let img = DynamicImage::ImageRgba8(ImageBuffer::from_fn(256, 256, |x, y| {
        let v = if (x + y) % 2 == 0 { 0 } else { 255 };
        Rgba([v, v, v, 255])
    }));
    let jpeg = exif_adobe_rgb_jpeg(&img);
    let cs = ImageColorSpace::detect(&jpeg, ImageFormat::Jpeg);
    assert_eq!(cs.source(), Source::ExifAdobeRgb);

    let managed = resize_image_managed(&img, 16, 16, &cs, &|| false).expect("managed resize");
    let m = managed.to_rgba8();
    let mp = m.get_pixel(8, 8).0;
    assert!(
        (184..=187).contains(&mp[0]) && mp[1] == mp[0] && mp[2] == mp[0],
        "expected the gamma-2.2 midtone ≈186 (sRGB would give ≈188, gamma-space ≈128): {mp:?}"
    );

    // Contrast: the sRGB fast path on the same pixels gives the sRGB midtone,
    // so the two paths are observably different — not a pass-through of each
    // other.
    let fast = resize_image_managed(&img, 16, 16, &ImageColorSpace::srgb(), &|| false)
        .expect("fast resize");
    let f = fast.to_rgba8();
    let fp = f.get_pixel(8, 8).0;
    assert!(fp[0] >= 188, "sRGB fast-path midtone: {fp:?}");
    assert!(
        mp[0] < fp[0],
        "managed ({}) and fast ({}) paths must differ",
        mp[0],
        fp[0]
    );
}

/// The EXIF fallback path end to end: a profile-less JPEG tagged Adobe RGB
/// must not take the sRGB path, must survive the pipeline with its gamma-2.2
/// transfer function honoured, and must save with the color space carried as
/// an ICC profile (SPEC §4).
#[test]
fn exif_adobe_rgb_fixture_is_not_assumed_srgb() {
    let img = patch_image();
    let jpeg = exif_adobe_rgb_jpeg(&img);

    let cs = ImageColorSpace::detect(&jpeg, ImageFormat::Jpeg);
    assert!(
        !cs.is_srgb(),
        "EXIF ColorSpace=2 must not take the sRGB fast path"
    );
    assert_eq!(cs.source(), Source::ExifAdobeRgb);
    assert!(
        cs.profile_bytes().is_some(),
        "the Adobe RGB profile must be carried for re-embedding"
    );

    // The pipeline runs on it: decode, managed resize (gamma 2.2 TRC), and
    // the grey patch survives the round trip.
    let (decoded, _) = load_image_from_bytes(&jpeg).expect("decode");
    let resized = resize_image_managed(&decoded, 32, 32, &cs, &|| false).expect("resize");
    let grey = resized.get_pixel(20, 16);
    assert!(
        grey[0].abs_diff(128) <= 3 && grey[1].abs_diff(128) <= 3 && grey[2].abs_diff(128) <= 3,
        "grey drifted through the Adobe RGB pipeline: {grey:?}"
    );

    // Save re-embeds the color space — now as a real ICC profile.
    let saved = encode_image(&resized, ImageFormat::Jpeg, 95).expect("encode save");
    let saved = embed_color_profile(&saved, ImageFormat::Jpeg, &cs);
    let cs2 = ImageColorSpace::detect(&saved, ImageFormat::Jpeg);
    assert_eq!(
        cs2.source(),
        Source::Icc,
        "a saved Adobe RGB file carries its profile as ICC"
    );
    assert!(!cs2.is_srgb());
}
