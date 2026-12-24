# To-do items

## Reimplement the preview display on GNOME's colour-managed stack (Option C; blocked on the toolkit)

Tier 1's colour management (SPEC §2/§3/§4/§8/§10, `doc/ColorFidelity.md`)
ships the wide-gamut **data** path: ICC detection at open, profile-aware
linear-light resampling, an sRGB-converted display-referred preview, and
profile re-embedding on save. What it does *not* ship is the **display
carrier**: the agreed Option B hands the compositor an explicit colour state
so a wide-gamut preview is shown colour-managed rather than merely converted
to sRGB. That is blocked on the toolkit, not on us — verified against the
installed crates and headers:

- **gtk4-rs 0.11.5 exposes none of the needed API**: no `GdkGLTexture`,
  `GdkColorState`, `GtkImage` or `GtkPicture` bindings, and
  `gdk_memory_texture_new` has no colour-state variant. The C side has the
  pieces (GDK 4.16+ `gdk_gl_texture_builder` with `set_color_state`; GDK
  4.22.5's `gdk_color_state_*` constructors — sRGB, sRGB-linear, rec2100-pq,
  rec2100-linear, oklab, oklch; notably **no** P3 constructor), but the Rust
  bindings surface none of it, and the GL builder would need a live GL
  context plus an app-side upload path we would have to raw-FFI.
- **What ships meanwhile:** the display-referred cairo fallback — preview
  pixels converted file-space → sRGB on the worker (perceptual intent), shown
  on the existing ARgb32 cairo surface (SPEC §8). Fully wired and
  unit-tested. The capability probe and the seam live in `src/display.rs`
  (`color_state_carrier_available()` returns false today).

**When GNOME lands the pieces (and gtk4-rs binds them), reimplement —
Option C:**

1. Once gtk4-rs binds `GdkColorState` plus a colour-state texture/snapshot
   API (or GTK lands a native colour-managed `GtkImage`/`GtkPicture` path):
   flip `color_state_carrier_available()` and route the preview through it —
   file-space pixels *plus* their colour state go to the compositor, and the
   worker-side sRGB conversion moves into the carrier (the cairo fallback
   keeps its conversion for toolkit versions without the carrier).
2. Add the preview's GL upload path if the carrier is a
   `GdkGLTextureBuilder` (live GL context + texture upload) — this is the
   "Option-B carrier + widget integration" half of the work.
3. Widget integration: move the preview off the manual cairo `DrawingArea`
   onto the bound widget, preserving SPEC §6's zoom/pan behaviour and §3's
   crop ghosts.
4. Revisit Tier 2 (Ultra HDR gain maps) on top of it: a rec2100-PQ colour
   state is the carrier for gain-map-reconstructed highlights — the
   P3 + gain-map photo that motivated Tier 1 was exactly this case, silently
   crushed to SDR by today's save path.

Do **not** attempt any of this before the bindings actually expose the API:
the runtime probe in `src/display.rs` is the cheap check; wiring raw FFI
against unbound, unstable API is precisely what the SPEC §11 vendoring
discipline exists to avoid.

## Verify pinch-to-zoom on real touchpad hardware

Everything that can be done without hardware is done: the cumulative-scale →
delta maths is unit-tested (`PinchZoomTracker` in `editing.rs`), and the
gesture wiring is code-verified against SPEC §6 — `begin` resets the tracker
baseline, `scale_changed` zooms about the pinch centroid, the zoom goes
through the same clamped `zoom_by` as the wheel, and the gesture is suspended
while crop selection is on. What remains needs a physical touchpad or
touchscreen: **no headless harness can synthesise XI2 touch events** (AT-SPI
exposes widgets and actions, not touch; XTEST fakes core events only; GDK has
no touch-emulation knob; `/dev/uinput` injection needs root plus a
libinput-driven server). On a laptop, open an image and pinch: the view should
zoom about the pinch centroid, clamped like the wheel zoom; also check the
pulse bar's side-to-side sweep reads well at 60 Hz. The exact steps, the
harness limitations and the ordered suspect list live in
`doc/Development.md` ("Pinch-to-zoom: what is verified, and the hardware check
that is not").

## Completed on the `pipeline-experiments` branch (2026-12)

- **Wide-gamut colour management (Tier 1, Option B)** — ICC detection at
  open (JPEG `APP2`/EXIF, PNG `iCCP`), profile-aware linear-light resampling
  via vendored lcms2 bindings (SPEC §11 exception), display-referred sRGB
  preview conversion, and profile re-embedding on save; profile-free sources
  stay on the byte-identical sRGB fast path. Rationale, boundaries and test
  evidence in `doc/ColorFidelity.md`; the display-carrier follow-up is the
  Option-C item above.
- **GEGL** evaluated and deferred — evidence, cost and revisit criteria in
  `doc/GEGL.md`; the decision is recorded in SPEC §11 (no §11 exception
  granted).
- **Colour accuracy during image operations** — the plan and its rationale in
  `doc/ColorFidelity.md`; implemented as linear-light, premultiplied-alpha
  resampling in `resize_image` with unit tests that fail loudly on a
  gamma-space regression (SPEC §3 Resize, §8).
- **Headless display tests** — the `make test-gui` lane drives the real binary
  under Xvfb/Xephyr with a private D-Bus + AT-SPI stack: Save gating,
  operation selection, the rotate+save round-trip (the file on disk is the
  oracle) and the read-only-save error path; `scripts/check-gui-e2e-deps.sh`
  gates on the system packages (lore in `doc/Development.md`). It also caught
  a real bug: the Convert combo was not seeded with the source's format, so
  opening a PNG armed Convert at load (fixed; SPEC §3 Convert).