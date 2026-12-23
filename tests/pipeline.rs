//! Integration tests for the operation pipeline and the save error paths.
//!
//! These run under plain `cargo test` and need no display server: they compose
//! the same GTK-free primitives the UI pipeline uses (select operations → apply
//! in order → save), and exercise the failure modes (read-only target, missing
//! directory) so an error can never be silently ignored.

use image::{DynamicImage, GenericImageView, ImageFormat, Rgb, RgbImage};
use std::os::unix::fs::PermissionsExt;
use trimphoto::editing::{
    OutputFormat, encode_image, flip_image, load_image, load_image_from_bytes, resize_image,
    rotate_image, save_converted_image, save_in_original_format,
};

fn sample() -> DynamicImage {
    let img = RgbImage::from_fn(64, 32, |x, y| {
        Rgb([(x * 4) as u8, (y * 8) as u8, ((x + y) % 256) as u8])
    });
    DynamicImage::ImageRgb8(img)
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("qpe-it-{name}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .map(|s| {
            s.lines()
                .any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false)
}

/// Selecting resize → rotate → flip and saving must compose in list order and
/// survive a round-trip through disk.
#[test]
fn selecting_ops_in_order_composes_and_saves() {
    let mut out = resize_image(&sample(), 32, 16).expect("resize");
    out = rotate_image(&out, 90).expect("rotate");
    out = flip_image(&out, true, false).expect("flip");
    assert_eq!(out.dimensions(), (16, 32));

    let dir = temp_dir("compose");
    let path = dir.join("out.png");
    save_in_original_format(&out, &path).expect("save");
    let reloaded = load_image(&path).expect("reload");
    assert_eq!(reloaded.dimensions(), (16, 32));
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

/// Encoding then decoding back (what the preview does) preserves geometry.
#[test]
fn encode_decode_roundtrip_preserves_geometry() {
    let img = sample();
    let bytes = encode_image(&img, ImageFormat::Png, 50).expect("encode png");
    let (decoded, fmt) = load_image_from_bytes(&bytes).expect("decode");
    assert_eq!(fmt, ImageFormat::Png);
    assert_eq!(decoded.dimensions(), img.dimensions());
}

/// Saving over a read-only file must fail, not silently succeed or panic.
#[test]
fn saving_to_readonly_file_errors() {
    if is_root() {
        return; // root bypasses file permissions
    }
    let dir = temp_dir("readonly");
    let path = dir.join("ro.png");
    sample().save(&path).expect("seed file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))
        .expect("make read-only");

    let result = save_in_original_format(&sample(), &path);
    assert!(result.is_err(), "write to a read-only file must fail");

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("restore");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

/// Converting into a directory that does not exist must fail cleanly.
#[test]
fn converting_to_missing_directory_errors() {
    let dir = temp_dir("missing");
    let bogus = dir.join("no-such-dir").join("out.jpg");
    let result = save_converted_image(&sample(), &bogus, OutputFormat::Jpeg, 80);
    assert!(result.is_err(), "write into a missing directory must fail");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}
