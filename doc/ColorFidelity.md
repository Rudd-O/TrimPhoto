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