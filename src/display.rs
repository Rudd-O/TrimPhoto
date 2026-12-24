//! Display hand-off for the preview — the Option B seam (SPEC §8).
//!
//! The agreed color-managed display path (Option B) hands the compositor an explicit
//! color state, so a wide-gamut preview can be shown *color-managed* rather
//! than merely converted to sRGB. That needs GDK 4.16+'s color-state texture
//! APIs (`GdkGLTextureBuilder::set_color_state`, or an equivalent
//! snapshot-texture color state), which **gtk4-rs 0.11.5 does not expose** —
//! verified against the crate's bindings: there are no `GdkGLTexture`,
//! `GdkColorState`, `GtkImage` or `GtkPicture` bindings, and
//! `gdk_memory_texture_new` has no color-state variant.
//!
//! So the shipped preview is the display-referred cairo fallback: the worker
//! converts file-space pixels to sRGB (SPEC §8, `color::ImageColorSpace`) and
//! the existing ARgb32 cairo surface shows them. That fallback is fully
//! wired and unit-tested; what is missing is only the *carrier*.
//!
//! [`color_state_carrier_available`] is the capability probe the future GL
//! carrier flips: when the bindings expose a color-state texture builder
//! (and the app grows a GL upload path for the preview — TODO.md tracks both,
//! together with the Option-C reimplementation for when GNOME lands the
//! pieces), it returns true and the worker's sRGB conversion moves into the
//! carrier, which then receives file-space pixels plus their color state.

/// Whether the toolkit can carry an explicit color state to the display
/// (SPEC §8, Option B seam). False today: gtk4-rs 0.11.5 exposes no
/// color-state texture builder, so the display-referred sRGB cairo fallback
/// is the only carrier.
pub fn color_state_carrier_available() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cairo_fallback_is_the_current_carrier() {
        // Documents the verified toolkit gap: until gtk4-rs exposes a
        // color-state carrier, the probe must report false and the
        // display-referred sRGB fallback (SPEC §8) is what ships.
        assert!(!color_state_carrier_available());
    }
}
