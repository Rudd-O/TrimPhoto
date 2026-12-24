# To-do items

## More (and intelligent) resize presets

There is room for a More... button next to the three preset sizes for resize.

We need a popover that appears after activating the More... button which shows:

* Fit in 640x480
* Fit in 720p
* Fit in 1080p

(first is vga, second is 1280x720 and third is 1920x1080)

Perhaps the labels should be more honestly written.  If the image is wider than tall, they should just say 640x480, 1280x720 and 1920x1080.  If the image is taller than it is wide, they should just say 480x640, 720x1280 and 1080x1920.  The why of this paragraph will become clear in an instant.

The presets should do the following:

* IF "keep proportions" is disabled:
  * if the image is wider than it is tall: set the width to the larger of the two preset numbers, and the height to the smaller of the two preset numbers
  * if the image is taller than it is wide: set the height to the larger of the two preset numbers, and the height to the smaller of the two preset numbers

* If "keep proportions" is enabled:
  * reduce both the height and the width of the image until the image fits in the bounding box given by the two values of the activated dimension preset, while keeping proportions
  * importantly, if the image is taller than it is wide, you must reverse the numbers in the activated dimension preset before doing the calculation (so that portrait images fit in e.g. 1080x1920 instead of 1920x1080)

As usual spec the change before implementing.

## Reimplement the preview display on GNOME's color-managed stack (Option C; blocked on the toolkit)

The color management just shipped (SPEC §2/§3/§4/§8/§10,
`doc/ColorFidelity.md`) covers the wide-gamut **data** path: ICC detection at open, profile-aware
linear-light resampling, an sRGB-converted display-referred preview, and
profile re-embedding on save. What it does *not* ship is the **display
carrier**: the agreed Option B hands the compositor an explicit color state
so a wide-gamut preview is shown color-managed rather than merely converted
to sRGB. That is blocked on the toolkit, not on us — verified against the
installed crates and headers:

- **gtk4-rs 0.11.5 exposes none of the needed API**: no `GdkGLTexture`,
  `GdkColorState`, `GtkImage` or `GtkPicture` bindings, and
  `gdk_memory_texture_new` has no color-state variant. The C side has the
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

1. Once gtk4-rs binds `GdkColorState` plus a color-state texture/snapshot
   API (or GTK lands a native color-managed `GtkImage`/`GtkPicture` path):
   flip `color_state_carrier_available()` and route the preview through it —
   file-space pixels *plus* their color state go to the compositor, and the
   worker-side sRGB conversion moves into the carrier (the cairo fallback
   keeps its conversion for toolkit versions without the carrier).
2. Add the preview's GL upload path if the carrier is a
   `GdkGLTextureBuilder` (live GL context + texture upload) — this is the
   "Option-B carrier + widget integration" half of the work.
3. Widget integration: move the preview off the manual cairo `DrawingArea`
   onto the bound widget, preserving SPEC §6's zoom/pan behaviour and §3's
   crop ghosts.
4. Revisit Ultra HDR gain maps on top of it: a rec2100-PQ color
   state is the carrier for gain-map-reconstructed highlights — the
   P3 + gain-map photo that started the color work was exactly this case, silently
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

