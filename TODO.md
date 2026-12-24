# To-do items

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