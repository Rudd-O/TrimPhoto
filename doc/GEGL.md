# GEGL evaluation — considered 2026-12, deferred

TODO item, resolved 2026-12. The question was whether to adopt GEGL as the
image-manipulation pipeline: a responsive, fast app that preserves image
quality and leaves room for many more operations later. SPEC §11 records the
decision; this is the evidence behind it.

## What we found

**The Rust bindings exist.** The TODO assumed we might have to vendor
"the gegl 0.4.0 crates". They are on crates.io, from GNOME World's
[gegl-rs](https://gitlab.gnome.org/World/Rust/gegl-rs) (authors: Bilal
Elmoussaoui, Hubert Figuière):

| crate | version | notes |
| --- | --- | --- |
| `gegl` | 0.4.0 (2026-05) | Node/Operation/Buffer/Processor/Config API, ~5.6k downloads, 2 dependents |
| `gegl-sys` | 0.4.0 | FFI; needs `gegl-0.4` + `babl` via pkg-config/system-deps |
| `babl` / `babl-sys` | 0.1.2 / 0.1.0 | pixel-format conversion |

All four are **GPL-3.0-or-later** (compatible with this project's licence,
but it changes the "every linked crate is permissive" audit in SPEC §13).
MSRV 1.83. They require `glib ^0.22` — this project is on glib 0.22.11, so
there is **no glib version clash**, which was the main technical risk and
it checks out.

**Fedora ships the C library, not the bindings.** The TODO's "not in Fedora
(yet)" is half-true:

- `gegl04` 0.4.72 and `babl` 0.1.128 **are** packaged (fc43 → rawhide), with
  `gegl04-devel` for building. (This machine already has `gegl04` installed.)
- No `rust-gegl`, `rust-gegl-sys`, `rust-babl` or `rust-babl-sys` RPMs exist
  in Fedora at the time of writing.

SPEC §11 forbids crates without Fedora RPMs unless an exception is granted,
so adoption would mean either **vendoring four crates** (an exception the
spec explicitly contemplates) or **packaging them upstream** first.

**The bindings are young.** First release 2024-03; the 0.4.0 that matches
gegl 0.4.14 landed 2026-05; two dependents; docs are thin (the TODO's own
"when to think twice" note about GObject lifecycle and sparse Rust docs is
accurate). The API surface is complete in principle (graph serialisation,
operation introspection, tile handlers, OpenCL hooks), but nobody has shaken
it out much yet.

## What GEGL would buy us — and what we actually need

GEGL's strengths (from the TODO's own summary, verified against the API):
non-destructive DAG, demand-driven ROI evaluation, tiled larger-than-RAM
buffers, a 32-bit linear float pipeline via babl, hundreds of introspectable
operations, OpenCL.

TrimPhoto's reality (SPEC §3, §8, §12):

- the operation list is a **fixed linear chain** — crop → resize →
  rotate/flip → convert; there is no interactive graph, no layers, no
  per-node undo (undo is explicitly out of scope, SPEC §12);
- the whole image lives in RAM for the session and the preview re-runs the
  chain off-thread with cancellation — ROI/tile machinery would only pay off
  for canvases that do not fit in RAM, which is not our target (30-megapixel
  JPEGs are the stated worst case, and they fit);
- the colour-accuracy goal — GEGL's headline quality win — is achievable
  without the engine: `doc/ColorFidelity.md` implements exactly what babl
  does internally (linear-light, premultiplied filtering) on top of the
  `image` crate we already have, with unit tests proving it;
- the "way more operations in the future" goal is real but speculative; when
  it arrives (curves, colour adjustments, compositing), the operation count —
  not the pipeline shape — is what grows, and that argues for revisiting.

## What adoption would cost

1. A rewrite of `perform_pipeline` onto GeglBuffer/Node/Operation GObjects,
   with the preview surface fed from a GEGL buffer instead of a cairo
   `ImageSurface` over our own pixels.
2. Packaging: four new RPMs (rust-gegl, rust-gegl-sys, rust-babl,
   rust-babl-sys) in Fedora, or vendoring + a SPEC §11 exception + a
   build-server change to carry them.
3. A GPL-3-only dependency closure change (SPEC §13 audit re-worded).
4. Ongoing risk surface: young bindings, GObject lifetimes across the FFI,
   and a C library (gegl04) whose API still moves between 0.4.x releases.

## Decision

**Defer GEGL. No SPEC §11 exception granted.** The quality goal is met
natively (linear-light premultiplied resampling, tested); the architecture
goals GEGL serves (DAG, ROI, huge canvases, operation library) are not
TrimPhoto's today, and the packaging + rewrite cost is real and immediate.

## When to revisit

Any of:

- the app grows non-destructive/layered editing, or a long operation list
  where GEGL's introspectable operations would generate UI for free;
- preview latency on very large images becomes unacceptable and tiling/ROI
  becomes the only fix;
- Fedora packages `rust-gegl`/`rust-babl` (or the project decides to vendor
  them and grant the §11 exception);
- the gegl-rs bindings reach a stable, widely-depended-upon release.

If adopted, the migration path is: keep `src/editing.rs` as the fallback and
test oracle, move one operation at a time (resize first — it is the one with
a direct GEGL equivalent, `gegl:scale`) behind the existing
`PipelinePlan`/`perform_pipeline` seam, and compare outputs against the
current tests before switching the preview over.