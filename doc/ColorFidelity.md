# Colour accuracy during image operations — the plan (and what shipped)

TODO item, resolved 2026-12. This records *why* resizing used to drift in
colour, what the plan was, and what the code does now (SPEC §3 Resize and
§8's resampling bullet are the normative statement).

## The problem

Naive resampling distorts colour in four distinct ways:

1. **Averaging in the wrong space.** PNG/JPEG pixels are gamma-encoded sRGB.
   Filtering those codes directly (averaging, Lanczos lobes, …) skews
   brightness weights: a 50/50 mix of pure black and pure white light must
   re-encode to ≈ 188/255 sRGB (the mid-grey *of light*), but averaging the
   codes gives ≈ 128 — shadows and midtones darken, saturated hues shift.
2. **Straight-alpha bleeding.** Transparent pixels often carry garbage RGB
   (frequently black or white) under their alpha. Filtering channels
   independently mixes that garbage into neighbouring opaque pixels —
   fringing and haze along every alpha edge.
3. **Edge bleeding / halos.** Wide filters (Lanczos) mix across hard
   boundaries; this is inherent to the filter choice, not to the colour
   space, and is bounded (Lanczos3 is the quality/blur middle ground we keep).
4. **Aliasing and compression artifacts.** Downscaling without proper
   pre-filtering folds high frequencies into moiré; resizing an already
   compressed JPEG amplifies its 8×8 blocks. Pre-filtering is what Lanczos3
   provides; artifact amplification is inherent to re-encoding lossy sources.

## What the pipeline used to do

`resize_image` called the `image` crate's `resize_exact` on the decoded
pixels — i.e. problems 1 and 2 verbatim: gamma-encoded codes, filtered with
straight alpha. The `image` crate's own `resize` documentation says exactly
what it expects from the caller:

> This method assumes alpha pre-multiplication for images that contain
> non-constant alpha. This method typically assumes that the input is
> scene-linear light. If it is not, color distortion may occur.

For reference on the other stacks: **GdkPixbuf** does no colour-managed
resampling at all (it samples codes; that is why gdk-pixbuf-based pipelines
show the same darkening). **GIMP/GEGL** avoid the problem structurally: babl
converts everything to a 32-bit *linear-light* float format and GeglBuffer
tiles are filtered **premultiplied**, so neither problem can occur inside the
engine.

## The plan

Do what GEGL does internally, without GEGL (see `doc/GEGL.md` for why the
engine itself was deferred):

1. **Decode sRGB → linear light** (IEC 61966-2-1 piecewise curve) per channel.
2. **Premultiply by alpha** — transparent pixels contribute zero colour.
3. **Resample in linear float** with Lanczos3 (the `image` crate's filter,
   fed exactly the input format it documents).
4. **Unpremultiply, clamp, re-encode linear → sRGB** at the *source's* bit
   depth (8-bit in → 8-bit out, 16-bit in → 16-bit out).
5. **1:1 resize is the identity** — never round-trip pixels through the
   filter when nothing changes.

Scope: the 8/16-bit RGB(A) types PNG and JPEG decode to (`Rgb8`, `Rgba8`,
`Rgb16`, `Rgba16`). Luma-only and float sources keep the previous
`resize_exact` path — behaviour unchanged for them, documented as a known
boundary.

## Test evidence (src/editing.rs, `cargo test --lib`)

- `srgb_linear_conversion_roundtrips_every_u8_code` — the decode→encode pair
  is lossless on the whole 8-bit grid, so flat colours never drift by ±1.
- `srgb_linear_known_values` — anchors the curve (128/255 sRGB ≈ 0.2158
  linear; linear 0.5 → ≈ 188/255 sRGB).
- `resize_blends_in_linear_light_not_gamma_space` — a 1-px black/white
  checkerboard downscaled 16:1 must land at ≈ 188 everywhere (mirror-symmetric
  taps make the 50/50 light mix exact). Gamma-space filtering would give
  ≈ 128 — the test fails loudly if that regresses.
- `resize_premultiplies_alpha_so_transparent_garbage_cannot_bleed` — opaque
  red beside fully-transparent white garbage: the boundary stays pure red
  (RGB unchanged, alpha blended) and the transparent region stays exactly
  zero. Straight-alpha filtering washes the boundary toward white.
- `resize_preserves_bit_depth` — 16-bit sources come out 16-bit, values
  intact.
- `resize_to_same_dimensions_is_byte_identical` — the 1:1 identity.
- Pre-existing `resize_preserves_transparency`, `resize_preserves_flat_colours`
  and the integration suite keep passing unchanged.

## Cost & known boundaries

- **Memory/CPU:** the linear path holds a full-frame f32 premultiplied
  intermediate (≈ 16 B/px) plus the filter's own f32 intermediate — roughly
  double the old path's peak for a 30-megapixel frame. It runs on the
  cancellable preview worker (SPEC §8), so the UI never blocks; tiling is the
  optimisation to reach for if large photos ever hurt.
- **Grayscale/float sources** fall back to the old path (boundary above).
- **Encode path untouched:** JPEG quality handling, alpha-composite-onto-white
  and PNG effort are unchanged — this plan is about *resampling* only.
- Items 3 and 4 of the problem list (halos, moiré, JPEG artifact amplification)
  are filter/source properties, not colour-space errors; Lanczos3 plus the
  unchanged encode path is the agreed trade-off.

## Tier 1: wide-gamut colour management (2026-12, shipped)

The sRGB-linear path above assumes every source is sRGB. Wide-gamut sources
break that assumption in three places, all fixed together (SPEC §2, §3, §4,
§8, §10):

1. **Detection.** The colour space is read from the file itself: a JPEG
   `APP2 ICC_PROFILE` segment (reassembled from its seq-ordered chunks) or a
   PNG `iCCP` chunk (zlib-inflated via `miniz_oxide`); a JPEG without a
   profile falls back to its EXIF `ColorSpace` tag (1 = sRGB, 2 = Adobe RGB);
   no profile anywhere → sRGB assumed. Detection runs once per open and the
   result travels with the decoded source.
2. **Resampling.** `resize_image_managed` dispatches: profile-free sources
   take the byte-identical sRGB fast path above (no lcms handles exist, so
   their behaviour cannot change); profiled sources decode through their own
   ICC profile to **16-bit linear light in the file's primaries**, filter
   premultiplied in f32, and re-encode through the profile. The transforms
   run source-profile ↔ a virtual profile carrying the same primaries with an
   identity transfer curve, so lcms2 owns all transfer-function and
   white-point bookkeeping — an Adobe RGB (gamma 2.2) source is decoded with
   *its* curve, not sRGB's.
3. **Display & save.** The cairo preview surface is display-referred (sRGB),
   so profiled sources get their preview pixels converted file-space → sRGB
   (lcms2, perceptual intent — out-of-gamut colours compress into the display
   gamut rather than clip) on the worker before upload; the commit path keeps
   file-space pixels and re-embeds the source profile into the saved bytes
   (JPEG `APP2`, PNG `iCCP`), so a saved file keeps the colour space it was
   opened with.

The engine is the vendored lcms2 bindings (`vendor/lcms2`, a SPEC §11
exception — the crates.io bindings are not packaged for Fedora; the C library
is the system `lcms2`, MIT-style, dynamically linked).

The display hand-off is **Option B**: the display-referred cairo fallback
ships fully wired, but a *colour-state-carrying* carrier (GDK 4.16+
`GdkGLTextureBuilder`/`GdkColorState`) is not reachable through gtk4-rs
0.11.5's bindings — no `GdkGLTexture`/`GdkColorState`/`GtkImage`/`GtkPicture`
bindings exist, and `gdk_memory_texture_new` has no colour-state variant.
`src/display.rs` carries the capability probe and the seam; TODO.md tracks
the carrier and the Option-C reimplementation for when GNOME lands the
pieces.

### Test evidence (src/color.rs, `cargo test --lib`)

- `jpeg_icc_roundtrips_in_order` / `png_iccp_roundtrips` — container
  detection reassembles single and split (seq-ordered) APP2 segments and
  inflates iCCP back to the exact profile bytes.
- `exif_color_space_fallback` — a profile-less JPEG tagged Adobe RGB does
  **not** take the sRGB path.
- `p3_red_decodes_to_linear_red_and_roundtrips` — pure P3 red decodes to
  linear (1, 0, 0); mid-grey survives decode → encode within a code; the
  sRGB profile decodes 128 to ≈ 0.2158 linear, anchoring the TRC direction.
- `display_conversion_maps_wide_gamut_into_srgb` — out-of-gamut P3 red lands
  on the sRGB boundary without contamination; neutrals survive exactly; a
  saturated P3 colour is remapped (the preview path colour-manages, it does
  not pass bytes through).
- `managed_resize_preserves_flat_colours_and_mixes_in_linear_light` — an
  Adobe RGB flat grey survives the round trip ±1, and a red/green
  checkerboard downscaled 2:1 lands at ≈ 186 (linear-light mixing through
  gamma 2.2), not the ≈ 128 gamma-space averaging gives.
- `embed_color_profile_dispatches_per_format` — the commit-path helper
  re-embeds for JPEG and PNG and passes profile-free sources through.
- `display_referred_converts_and_preserves_alpha` — the preview conversion
  keeps alpha untouched.
- The sRGB fast path's own suite (`resize_to_same_dimensions_is_byte_identical`
  and friends) is unchanged and still green: profile-free behaviour is
  byte-identical to pre-Tier-1.