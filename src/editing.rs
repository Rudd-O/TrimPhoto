//! Image-processing operations used by TrimPhoto.
//!
//! The functions in this module are intentionally independent from GTK so they
//! can be unit-tested without a display server.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, GenericImageView, ImageFormat, Rgb, RgbImage};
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
    let mut cursor = Cursor::new(Vec::new());

    match format {
        ImageFormat::Jpeg => {
            flatten_onto_white(image).write_with_encoder(JpegEncoder::new_with_quality(
                &mut cursor,
                quality.clamp(1, 100),
            ))?;
        }
        ImageFormat::Png => {
            image.write_with_encoder(PngEncoder::new_with_quality(
                &mut cursor,
                png_compression_type(100), // max effort, always (SPEC §7)
                PngFilterType::Adaptive,
            ))?;
        }
        _ => image.write_to(&mut cursor, format)?,
    }

    Ok(cursor.into_inner())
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
    let little = cfg!(target_endian = "little");
    let (chunks, _remainder) = rgba.as_chunks::<4>();
    let mut out = Vec::with_capacity(rgba.len());
    for px in chunks {
        if little {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        } else {
            out.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
        }
    }
    out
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

/// Resize to exactly the requested pixel dimensions.
///
/// The caller is responsible for preserving the aspect ratio when both fields
/// are linked; this function deliberately honours both values exactly.
pub fn resize_image(image: &DynamicImage, width: u32, height: u32) -> EditResult<DynamicImage> {
    if width == 0 || height == 0 {
        return Err("Image dimensions must be greater than zero".into());
    }

    Ok(image.resize_exact(width, height, FilterType::Lanczos3))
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
    fn resize_preserves_flat_colours() {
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
    fn rotate_and_flip_preserve_colours_exactly() {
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
}
