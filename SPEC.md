# TrimPhoto — Specification

A small single-window GTK4 / libadwaita image utility in the style of modern
GNOME apps: open an image from its first command-line argument, preview it
full-window, and apply operations (resize, convert, save-as) from a left
utility pane.

This document records the agreed requirements. Behaviour marked **must** is a
hard requirement; the rest is intended behaviour that should not regress
without discussion.

## 1. Window, layout & GNOME HIG

- Single `AdwApplicationWindow`; the main content is the image preview and it
  fills the entire content area.
- A **left utility pane** implemented as an `AdwOverlaySplitView` sidebar:
  - it **must** toggle with **F9**;
  - it overlays the content when the window is narrow (split-view behaviour);
  - it is a **boxed list** (`boxed-list` CSS) of operations built from
    `AdwExpanderRow`s, with settings as proper rows (spin rows, combo row,
    scales), not free-form controls.
- The operations list starts at the top of the pane: there is **no "Edit image"
  heading** and **no "Current size" label**.
- Header bar:
  - left side holds the zoom controls (see §6) and the sidebar toggle;
  - right side holds **Save as** (non-default) and **Save** (a blue
    `suggested-action` button). The primary button is labelled **Save**, not
    "Apply": there is no Revert in this app and "Apply" would imply one.

## 2. Opening an image

- The image path is taken from the **first command-line argument**.
- `file://` URIs and any GIO-resolvable path (including **gvfs** remote mounts)
  **must** work; all file I/O goes through GIO (`load_contents`, `replace`,
  `parent`, `resolve_relative_path`) and the app uses `HANDLES_OPEN` so paths
  and URIs are both accepted.
- **Launched with no file argument** (app grid, desktop entry), the app
  **must** present a **file chooser** instead: GTK's `FileDialog`, which rides
  the xdg-desktop-portal file chooser when a portal is available (the GNOME
  norm) and falls back to an in-process dialog otherwise. The chooser offers
  two filters — **PNG and JPEG images** (the default) and **All files** — so
  an incompatible file stays selectable "anyway".
- Cancelling the chooser, or the chooser failing, exits the app without
  opening a window.
- If the chosen file is **not a PNG or JPEG** — judged by its *content*, not
  its name — a pop-up appears saying the file has an **incompatible format**,
  and the app exits once the pop-up is dismissed; no editor window opens for
  it. (A file that passes this gate but fails to decode still follows §5's
  toast.)
- The command-line path is unchanged: a first argument opens straight into
  the editor, and a load failure there is a toast (§5), not the pop-up.
- Loading is **asynchronous** (see §5); the window must not block on decode.
- **Color space detection (must):** when a file is opened its color space is
  detected from the file itself — a JPEG `APP2 ICC_PROFILE` segment or a PNG
  `iCCP` chunk carries an ICC profile; a JPEG without one falls back to its
  EXIF `ColorSpace` tag (1 = sRGB, 2 = Adobe RGB; 65535/missing = uncalibrated,
  sRGB assumed); a file with no profile at all is treated as **sRGB** (the PNG
  specification's default; for JPEG the long-standing convention). The
  detected space travels with the decoded source for the whole session
  (§8, §10).

## 3. Operations

Five operations live in the boxed list, in list order — which *is* the
execution order: **Crop → Resize → Rotate → Flip → Convert**. The rules they
share come first; each operation's own rules follow in its subsection.

### Common rules

- Operations are **combinable** and there are **no checkboxes**: an operation
  is in the pipeline exactly when its controls differ from the defaults they
  are seeded with — its "off" state. Nothing to tick, nothing to untick; an
  operation at its defaults is **skipped**.
- **All active operations are applied in list order** (top to bottom of the
  boxed list). The visual order *is* the execution order.
- Every row is a **disclosure** (expander) and **all rows are disclosed by
  default**; the chevron only hides or shows the parameters.
- Each operation's controls include its **reset**: Crop's **Reset crop**
  button, Resize's **1:1** preset, Rotate's **None** button, Flip's two
  toggles, Convert back to the source's own format/quality.
- **Transparency (must):** operations that keep the pixel format (resize,
  rotate/flip, and saving to PNG) **preserve the alpha channel**. JPEG cannot
  store transparency, so converting an image with alpha to JPEG must
  **composite it onto a white background** — never silently drop the alpha
  (the `image` crate's JPEG encoder drops the alpha channel but keeps the raw
  RGB of transparent pixels, which are usually black garbage).

### Crop

Listed **first**: crop runs before every other operation (crop → resize
operates on the cropped region).

- it shows: a region-picker toggle button (tooltip **Select a
  region**), **Top / Left / Bottom / Right** spinners holding insets in source
  pixels (default 0 = whole image), and a **Cropped size** tile showing the
  size the result will have (source minus the clamped insets).
- while any inset is set the strips the bounding box excludes draw as
  **semi-transparent ghosts flush against the preview image's edges** — in
  *any* zoom mode — hinting that those pixels will disappear. The ghosts never
  cover the kept image (the rubber band's dim takes over the hint while
  selecting).
- the preview is the cropped result, so **fit view** frames exactly the area
  that will remain.
- **Selection mode:** pushing the region button keeps it depressed; while on,
  *all* zoom/pan (wheel, drag-pan, pinch) is suspended, the header zoom
  controls grey out, and the cursor becomes a crosshair. Click + drag draws a
  rubber band: everything outside the box dims and the live W × H labels the
  band. On mouse-button release (or finger lift) the spinners are filled with
  the band's insets and the button un-presses. The band is measured on the
  preview **as displayed** — the current cropped result — and **composed with
  the insets already applied**, so re-picking crops the visible region rather
  than measuring the whole source again.
- a **Reset crop** button (refresh icon, tooltip **Reset crop**) beside the
  region button zeroes all four insets, restarting the crop from the whole
  image.
- a zero-size click (no drag) cancels the mode with no change; **Escape**
  cancels too.
- clamping: insets ≥ 0 and opposing insets must leave a ≥ 1×1 pixel region.
- after a save that changes dimensions the insets reset to 0 and the size tile
  updates.
- changing the crop insets resets the resize parameters to the
  new effective base (see Resize).

### Resize

- width and height are **linked by default** (editing one scales the other to
  preserve aspect ratio); linking can be toggled. Toggling *Keep proportions*
  **on** re-snaps the proportions to the source's: the current width is kept
  and the height is re-derived from the original aspect ratio.
- the resize base is the **effective dimensions** at resize's turn in the
  pipeline — the source minus the crop insets: the
  spinners' defaults, the presets and the aspect link all follow it, and
  changing the crop insets **resets the spinners** to the new
  base.
- a compact, centred row of linked preset buttons — **1:1**, **½**, **¼** —
  sets width/height to that fraction of the effective base size (the cropped
  size while insets are set), for quick reductions without typing. **1:1** is
  Resize's reset: it puts both spinners back on the effective base.
- a **More** button (menu-style, with its own dropdown arrow) at the end of
  the preset row opens a popover with three
  **fit-in-box** presets — 640×480 (VGA), 1280×720 and 1920×1080 — whose
  labels follow the image's orientation: landscape bases (width ≥ height)
  read **640×480**, **1280×720**, **1920×1080**; portrait bases read
  **480×640**, **720×1280**, **1080×1920** (a square base takes the landscape
  reading — a square fits either box to the same result). The box applies to
  the **effective base** (the cropped size), like every resize control, and
  behaves per *Keep proportions*:
  - **off:** the spinners take the box's two numbers exactly, in the image's
    orientation — landscape: width the larger number, height the smaller;
    portrait: height the larger, width the smaller.
  - **on:** both dimensions **shrink** (never grow) until the image fits the
    box oriented to the image — a portrait base fits the swapped box, so a
    portrait image lands inside e.g. 1080×1920 rather than 1920×1080 —
    keeping the current proportions; an image already inside the box is
    left as it is.
  As with every resize control, picking a preset schedules the preview
  pipeline and Save gates on its success (§4/§8).
- resizing overwrites the source in place and preserves the source format.
- **Color-accurate resampling (must):** the resampling filter mixes pixel
  values in **linear light**, never in gamma-encoded sRGB: each channel is
  decoded sRGB → linear before the filter runs and re-encoded linear → sRGB
  after, so averaging cannot darken midtones or shift hues the way gamma-space
  filtering does. Alpha is filtered **premultiplied** — a transparent pixel
  contributes no color to its neighbours — and unpremultiplied on the way
  out. The source's bit depth is preserved (an 8-bit source resizes to 8-bit,
  a 16-bit source to 16-bit), and a **1:1 resize is the identity**, byte for
  byte. The rationale and the measured behaviour live in
  `doc/ColorFidelity.md`; the preview-side rule is §8's color-fidelity
  bullet.
- **Wide-gamut sources (must):** when the source carries an ICC profile (§2),
  the decode/encode pair is that profile's own — lcms2 transforms the samples
  to linear light *in the file's primaries* before the filter runs and back
  after — so resampling a Display P3 or Adobe RGB image is exactly as correct
  as it is for sRGB. Profile-free sources keep the byte-identical sRGB fast
  path above: no lcms handles are created and their behaviour cannot change.

### Rotate / Flip

Ordered **after** Resize, never before, and as **two separate operations**:

- **Rotate**: a linked group of mutually exclusive push-in buttons —
  **None**, **90°**, **180°**, **270°** — exactly one depressed at a time
  (**None** by default); selecting one sets the rotation *absolutely* (no
  accumulation). Clicking the depressed button returns to **None**.
- **Flip**: two independent push-in/push-out **toggle** buttons (icons with
  tooltips) mirror the image horizontally / vertically; either may be on at
  the same time.
- Neither row carries a checkbox: an operation is on exactly when its
  controls are non-default — a selected rotation (Rotate) or an active flip
  (Flip) — and **None** / switching both flips off turns it back off.
- **Rotate** counts as a change iff a non-zero degree is selected; **Flip**
  counts as a change iff either toggle is on.

### Convert

- target format **JPEG** or **PNG**, chosen with a combo row.
- the combo is **seeded with the source's own format** when the image loads —
  Convert's "off" state is the source's format/quality (§3 common rules), so
  an untouched image has no active Convert and the Save buttons stay
  insensitive (§4 gating); the JPEG quality slider is seeded the same way
  (§7).
- JPEG has a **1–100 quality slider**; PNG has **no slider** — it always encodes at the maximum compression effort (SPEC §7).
- a tile below the quality slider (**Estimated size**) shows the predicted
  file size of the result in humanized bytes (§7); it reads an em dash until
  the first pipeline result lands.
- a further tile (**Saves as**) shows the new file name the result will be
  written to, so the user can see it will be saved under a different name; the
  tile is hidden when the format would not change.
- conversion writes a sibling file with the new extension (the source is left
  untouched).

## 4. Save and Save as

- **Save** (blue, suggested action) commits the pipeline result. (It was once
  labelled "Apply"; renamed because there is no Revert.)
- **Save as** is a non-default button beside Save. It opens a file chooser
  defaulted to the **existing filename** (with the extension appropriate to the
  effective output format) and the source folder. The chosen file's extension
  decides the output format.
- **Gating:** Save and Save as are sensitive only when **all three** hold:
  1. at least one operation is active (non-default);
  2. the pipeline **would actually change the image**. The change test is
     evaluated sequentially along the pipeline:
     - **Resize** counts as a change iff its target width/height differ from the
       running effective dimensions.
     - **Convert** counts as a change iff its target format differs from the
       running effective format, or — for the *same* format — iff the pixels
       would differ: for **JPEG** iff the slider quality differs from the
       running image's effective JPEG quality (so choosing JPEG for an already
       JPEG image at the same quality counts as *no* change); a same-format
       **PNG** re-compress changes file bytes but not pixels and therefore does
       **not** count.
     - **Rotate** counts as a change iff a non-zero degree is selected;
       **Flip** iff either flip toggle is on.
     - **Crop** counts as a change iff any inset is non-zero (all-zero is the
       whole image).
     - If no operation is active, both buttons stay insensitive.
  3. no pipeline is running or pending, and the most recent run **succeeded
     with the current controls**: a run **cancelled** by a newer control change
     never enables them — not even when its result lands late (§8) — and
     neither does a failed one (below).
- **Error handling (must):** no error is ignored anywhere in the pipeline. When a
  pipeline fails the error is shown in a dismissable banner (an **X** closes it)
  and **Save / Save as stay disabled** — a failed pipeline never re-enables them,
  and the stale in-RAM result is dropped so nothing stale can be committed. They
  re-enable only after a later pipeline succeeds.
- **Destination for Save:** if the effective output format differs from the
  source format, write a sibling file with the new extension; otherwise
  overwrite the source in place.
- **Overwrite confirmation:** writing to a path that already exists prompts
  "Overwrite existing file?" — **except** when that path is the document's own
  current path (the in-place save of the file you opened), which never prompts.
  Creating a brand-new file never prompts.
- **Keyboard:** Ctrl+S saves (same as Apply) and Ctrl+Shift+S opens Save as.
  Both are GActions (`app.save`, `app.save-as`); the Apply / Save as buttons
  mirror the actions' enabled state, so the accelerator is insensitive exactly
  when the button is.
- **Color profile preservation (must):** a saved file carries the color
  space it was opened with: the source's ICC profile is re-embedded in the
  output — JPEG `APP2 ICC_PROFILE` segments, PNG `iCCP` chunk — whether the
  bytes come from the pipeline's encoded result or a fresh re-encode, and
  whatever the output format is. A source with no profile saves without one
  (its sRGB assumption is unchanged).

## 5. Asynchronous load UX

- The window **must** present immediately, while the **utility pane and the
  action buttons are insensitive**.
- The decode runs on a **worker thread**; the UI thread stays responsive.
  While it decodes, the bottom progress bar (§8) pulses with **Loading…** —
  the old centred spinner is gone; the main view stays blank (at its minimum
  size) until the first preview lands.
- On completion the app seeds the controls (§6), shows the preview, and
  re-enables the pane and buttons.
- The main view has a sensible **minimum size** so it cannot collapse while
  loading.
- A load failure shows a toast and does not crash.

## 6. Zoom & pan

- The default zoom is **fit view** (whole image, centred — with crop insets set
  that is the cropped area, since the preview is the cropped result, §3); this
  is the "perfect" baseline.
- Header-bar zoom controls, on the **left** (HIG), spyglass style:
  - **fit view** button — returns to fit;
  - **zoom out** button — multiplies the current zoom by **0.8**;
  - **1× (actual size)** button — sets zoom to **1×**, positioned **between the
    zoom-out and zoom-in buttons**;
  - **zoom in** button — multiplies the current zoom by **1.25**.
- **Scroll wheel** zooms in/out about the pointer position.
- While crop selection mode is on (§3), **all** zoom/pan — wheel, drag-pan and
  pinch — plus the header zoom controls are suspended.
- **Pinch-to-zoom** (touchpad / touchscreen): a two-finger pinch zooms about
  the pinch centroid (GTK `GestureZoom`, which GTK feeds from touchpad pinch
  events). Each emitted gesture scale is applied as a delta from the previous
  emission; the baseline resets when a new pinch begins.
- **Dragging** the image (mouse **and** touch) **must** pan the image, but only
  when the view is **not** in fit view. Panning tracks the pointer **1:1**
  (the drag offset is cumulative from the drag start, applied to the offset
  captured at drag-begin). In fit view a pan attempt instead raises a
  **one-per-drag toast** explaining that zooming in or out is needed first —
  the view has nowhere to pan. **Pinch-to-zoom is unaffected**: it is a
  separate gesture and works in every zoom mode.
- All image interactions (zoom buttons, wheel zoom, drag-pan) are **disabled
  while a preview pipeline is running** (see §8).

## 7. Quality slider seeding (JPEG) and fixed PNG effort

- The **JPEG quality** slider is seeded from the loaded JPEG's **own quality**,
  recovered by parsing the JPEG **DQT** marker and inverting the libjpeg
  quality→scale mapping. If absent/unknown, default **90**.
- PNG has **no slider**: it always encodes at the **maximum** compression
  effort (DEFLATE level 9) — the compute is cheap and the slider bought
  nothing.
- The JPEG estimate is O(1) over the file header/compression stats only.
- **Estimated size tile:** below the JPEG quality slider, an **Estimated
  size** tile shows the predicted file size of the result in humanized bytes —
  `789 bytes` under 1 KiB, `456.78 KiB` / `12.34 MiB` above (two decimals,
  binary units). The prediction is computed on the preview worker whenever a
  result lands: the post-operation pixels are downscaled to a ≤384 px
  thumbnail, encoded at the effective format and quality (the JPEG slider
  value; PNG max effort), and scaled back up by the pixel ratio — so the tile
  tracks the quality slider, crop/resize dimensions and format choice without
  re-encoding the full image. It is a prediction, not the saved byte count: a
  profiled source's file additionally carries its ICC profile (§4), which the
  tile does not add, and content complexity makes the proxy approximate.
  Before the first pipeline result lands it reads **—**.

## 8. Real-time preview pipeline, progress overlay & cancellation

The on-screen preview is always the result of the **full active-operation
pipeline**, recomputed whenever anything that affects it changes:

- **Pipeline:** apply each active operation in list order to the in-RAM
  source → when **Convert** is active, encode to the target format and
  **decode the encoded bytes back**, so the preview shows real lossy artifacts
  (JPEG blocking, etc.); otherwise the preview is the clean post-operation
  pixels. A save always writes the encoded result.
- **The source stays in RAM:** the decoded source is read and decoded **once**
  at open and kept in memory; every pipeline run works from that copy instead
  of re-reading and re-decoding the file (a 30-megapixel JPEG would otherwise
  freeze the app on every control change). After a save writes a new file
  state the copy is dropped, and the next run re-reads once.
- **Off-thread & real-time:** the pipeline runs on a worker thread and is
  recomputed as controls change, so the user sees the true result before
  committing to a save.
- **RAM-only until commit:** all pipeline work — including the re-encode that
  produces the preview — happens in memory (or, if a stage must spill, a proper
  temporary file). **No file is written until the user explicitly saves**
  (Apply / Save as); previewing never touches the source or any output file.
- **Cancellation (real, not abandoned):** changing any operation control
  **cancels** an in-flight pipeline **at once** — the worker observes a
  cancellation flag / `Cancellable` between stages and aborts, and its result
  is discarded — and a new pipeline is started. The coalescing window is
  **550 ms** — never less than the agreed 200 ms floor, and long enough to
  outlast the spin-button auto-repeat initial delay (~500 ms), so holding an
  increment button never dispatches a preview: the gap between the last
  control change and the start of the pipeline that follows it is never
  shorter than the window, so dragging a slider or holding a stepper does not
  spawn one pipeline per event. A cancelled run's result may still land late (the
  worker can finish before it observes the flag); it is discarded like any
  other cancelled result — it updates nothing, does not flicker the bar off,
  and never enables Apply / Save as (§4).  Checks are not only between
  stages: the profiled resize polls the flag inside its own per-pixel loops
  (source unpack, premultiply, output conversion, repack), and the preview
  build checks between its substeps (display-referred transform, pixel→cairo
  conversion, premultiply) so a superseded worker winds down within one
  substep; only the monolithic library calls inside those loops — the
  Lanczos3 resample, DEFLATE, the lcms2 transforms — run to completion, and
  they bound cancellation latency.
- **No per-pixel work on the UI thread:** the pixel→cairo conversion — and,
  for profiled sources, the display-referred transform — runs on the load or
  pipeline worker; the UI thread only swaps the prepared pixmap in (a pointer
  swap plus one draw).  Revealing a freshly loaded image or a pipeline result
  must not block a frame callback.  Redraws that change only the crop ghosts
  blit a **cached raster** of the unchanged view transform instead of
  re-scaling the full image: stepping a crop field on a large image must stay
  responsive (the scaled blit was the per-step cost, proportional to the
  source's pixel count).
- **One worker at a time:** the gate that starts a pipeline checks two
  promises before spawning: at least 550 ms have passed since the last
  control change, and no worker is winding down (cancellation takes effect
  at the next stage boundary — a stage in progress runs to completion).
  Every control change re-arms the gate, so a burst of changes (spin
  auto-repeat, slider drag) never dispatches a pipeline per change and
  workers never stack.  One honest exception: an auto-repeat stream whose
  initial delay outlasts the quiet period may dispatch once on that gap;
  the following repeat cancels it.  The worker in flight winds down at a
  reduced scheduling priority, so the UI thread keeps its CPU.
- **Exit (must):** closing the window while a preview pipeline is in flight
  cancels that worker and closes the window immediately — quitting never
  waits on a preview worker.  Only an in-flight **save** defers exit (its
  bytes must land), and a quit requested mid-save is honoured when the save
  completes.  If the save **fails**, the quit request is dropped: the
  customary error surfaces and the window stays open.
- **While a pipeline runs:** Apply / Save as are disabled and **all image
  interactions (zoom, pan, wheel) are disabled**; a **pulsating progress bar
  overlays near the bottom of the main view, centred on it** (not on the
  whole window, whose left part is the utility pane) instead of
  obscuring the image with a centered busy page. The bar is a rounded
  track the app draws itself — dark and near-opaque, reading on any
  backdrop and theme — with the pulse / fill drawn on it and the label a
  centred overlay child in white bold, so the text draws **inside the
  bar's silhouette**; the bar measures itself around its label (≈1.5 em
  tall for one line). While a pipeline runs the label is the
  operation running *right now*, with an ellipsis (**Crop…**, then
  **Resize…**, **Rotate…**, **Flip…**, **Convert…**, and the preview build's
  **Preparing preview…** — the display-referred transform plus pixel
  conversion, the long tail on large sources), updated as the worker
  advances its stages; while a run is superseded and the newest has not been
  dispatched yet the bar reads **Restarting…** — the dying run's stage is
  about to be discarded, so naming it would misdescribe what is running;
  while a load runs (§5) it reads **Loading…**. During
  a commit the bar **must not** pulsate: it reads **Saving…** and advances
  determinately across the whole commit — the encode portion fills
  monotonically, against flushed encoded bytes where the encoder emits them
  incrementally and against an elapsed-time ramp scaled to the image's pixel
  count otherwise, capped at 90 % so a large encode never leaves the bar
  sitting still; the write portion completes it to 100 %.  Encode and write
  both run **off the UI thread** — no
  commit stage freezes the window (the encode once ran on the main thread and
  hung the app for seconds on large images).
- **Text placement (must):** any progress / pulsating bar's state / operation
  label — loading, per-stage pipeline, or saving — must render **inside the
  bar**, with the bar measuring itself around its text. A label beside or
  above the track, or invisible in any mode, is a bug. The file name need not
  appear in the bar: the window title already carries it. The dark track
  itself is the label's contrast mechanism — the app draws **no separate
  backdrop shape** (pill, scrim or the like) behind the label.
- **On completion:** the preview pixmap is replaced with the new pipeline
  result. The zoom level **must never change when applying changes** — no
  reset, no refit. In a non-fit (manual) zoom, the pan is adjusted *only* to
  keep the image's natural centre fixed in screen space when the dimensions
  change, so the picture pivots about its centre instead of drifting toward a
  corner. The view otherwise moves only via the explicit zoom/pan/fit controls
  or a window resize.
- The preview therefore reflects **every** active operation: lowering the
  resolution makes the preview visibly softer/blockier when enlarged, and
  converting shows the target format's artifacts. A poll only ever accepts its
  own run's result, so a stale in-RAM result can never mask a new one.
- **Color fidelity, resampling (must):** Resize filters in linear light with
  premultiplied alpha (§3 Resize): the preview of a resized image must never
  show the darkening/muddying that gamma-space averaging produces, and
  transparent pixels must never bleed color into opaque ones.
- **Color fidelity (must):** the preview must not shift the source's colors.
  Decoded pixels arrive in the `image` crate's RGBA order, but a cairo
  `ImageSurface` in `ARgb32` format stores `0xAARRGGBB` in *native* byte order
  — B,G,R,A on little-endian machines — so the buffer handed to the surface
  must be converted to that layout before upload. Feeding RGBA order straight
  through swaps red and blue on screen; the conversion lives in
  `rgba_to_cairo_argb32` and is unit-tested.
- **Color fidelity, display-referred preview (must):** the cairo surface is
  display-referred — it shows sRGB. For a profiled source the worker converts
  the preview pixels from the file's color space to sRGB (lcms2, perceptual
  intent: out-of-gamut colors are compressed into the display gamut, not
  hard-clipped) **before** upload, on the worker thread; sRGB sources skip the
  conversion and keep the byte-identical path. The commit path is unaffected:
  saved pixels stay in the file's own color space (§4). This conversion is
  the display-referred fallback of the agreed Option B; a color-state-
  carrying GL carrier (GDK 4.16+ `GdkGLTextureBuilder`/`GdkColorState`) is
  not reachable through gtk4-rs 0.11.5's bindings — the capability probe in
  `src/display.rs` reports that — and the carrier work is tracked in
  TODO.md together with the Option-C reimplementation.
- **Commit progress:** saving (Apply / Save as) writes the *previewed* result;
  its write stage reports real progress (`bytes_written / total`, via a chunked
  GIO output stream — `File::replace` + `write_all` in 256 KiB chunks, then
  `close`, gvfs-safe) in the same bottom overlay. The Processing/Encoding
  pulsating stages now belong to the preview pipeline above; the commit stage is
  write-only.

## 9. Exit behaviour during an in-flight save

While a save is running, requests to exit the application — the window close
button, `Ctrl+Q`, the session manager, or `gtk_application_quit` — are
**deferred, not ignored**:

1. **Exit requested while a save is running.** The close request is inhibited.
   The app does not exit; the save continues.
2. **Save succeeds after a deferred exit request.** The deferred request is
   honoured immediately: the application quits once the save has finished
   successfully. The user never has to ask twice.
3. **Save fails after a deferred exit request.** The app must **not** exit.
   Instead it shows the usual error toast (`Could not apply edit: …`), returns
   to the idle state, and keeps the window open so the user can see what went
   wrong and retry.
4. **A later exit request after a failed save is obliged.** Because the busy
   flag is cleared when the save finishes (success or failure), any subsequent
   close/quit request proceeds normally — the app exits.

### Rationale

- A save in progress must not be silently abandoned: a partially written file or
  a lost write is worse than a slightly delayed exit.
- A failed save is a user-facing error; exiting immediately would swallow the
  error message before it can be read, so the window stays up.
- Deferring (rather than blocking) keeps the UI responsive while the save
  finishes.

### Implementation notes

- `window.connect_close_request` checks the shared `BusyState.active` flag: while
  active it sets `pending_quit` and returns `Propagation::Stop`; otherwise it
  returns `Propagation::Proceed`.
- On save completion: success → clear `pending_quit` and, if it was set, call
  `Application::quit()`; failure → clear `pending_quit` (so the next exit request
  is obeyed) and surface the error toast.
- Only one save runs at a time: the action buttons are disabled for the duration,
  so `pending_quit` cannot be set by a second concurrent save.

## 10. I/O, codecs & portability notes

- **All file I/O uses GIO** so local paths, `file://` URIs and **gvfs** remote
  mounts all work identically.
- **Codec work uses the `image` crate** (decode/resize/encode) because the
  target system's `gdk-pixbuf` ships only WMF/XPM loaders (no PNG/JPEG). The
  preview surface is a cairo `ImageSurface` fed from the decoded pixels.
- Format/extension rules: resize preserves the source format and overwrites in
  place; convert writes a sibling with the new extension; save-as takes the
  format from the chosen file's extension (falling back to the source format).
- JPEG quality detection reads only the DQT marker — no decoding or
  re-encoding; PNG encodes at a fixed maximum effort (SPEC §7), so nothing is
  estimated for it at all.
- **Color management uses lcms2** (Little CMS 2) through vendored Rust
  bindings in `vendor/lcms2` — a §11 exception. Profile detection (JPEG
  `APP2 ICC_PROFILE` segment reassembly, PNG `iCCP` zlib inflate via
  `miniz_oxide`, EXIF `ColorSpace` fallback) and profile re-embedding (JPEG
  segment splice after SOI, PNG `iCCP` chunk with hand-rolled CRC32) live in
  `src/color.rs`. The transforms run source-profile ↔ a virtual profile
  carrying the same primaries with an identity transfer curve — i.e. 16-bit
  linear light in the file's own primaries — with lcms2 owning all
  transfer-function and white-point bookkeeping; the display-referred preview
  conversion (§8) is a separate perceptual-intent transform to sRGB.

## 11. Rust technicalia

The primary target platform for this application is Fedora.  Accordingly,
crates not available as RPMs to build with should not be used.  The
authoritative binary RPM build process in the build server will catch
cases when crates are not available.

Exceptions may be made to this rule on a case-by-case basis.  They will
be listed under this section.

- **GEGL — evaluated 2026-12, deferred (no exception granted).** The Rust
  bindings (`gegl` / `gegl-sys` / `babl` crates, GNOME World's gegl-rs) exist
  on crates.io but are **not packaged as Fedora RPMs**, and Fedora ships the
  C library itself as `gegl04`. Adopting GEGL would therefore mean vendoring
  four crates or packaging them upstream, plus a rewrite of the pipeline onto
  GObjects. TrimPhoto's operation list is a fixed linear chain (crop →
  resize → rotate/flip → convert) that needs none of GEGL's non-destructive
  graph, ROI or tiled-buffer machinery, and the color-accuracy advantage
  GEGL offers is captured natively instead (linear-light resampling, §3 /
  §8). The full evaluation and the criteria for revisiting the decision live
  in `doc/GEGL.md`.
- **lcms2 bindings — vendored in-tree (exception granted 2026-12).** The
  crates.io lcms bindings are not packaged for Fedora, and TrimPhoto needs
  real color management (ICC profiles: primaries + transfer functions) for
  wide-gamut sources (§2, §3, §8, §10), so the project vendors its own thin
  FFI layer — `vendor/lcms2`, a path dependency — over the *system* lcms2
  library (Fedora: `lcms2-devel` at build time, `lcms2` at runtime;
  MIT-style licence, dynamically linked). Only the surface TrimPhoto uses is
  bound: profile open/create/save/read-tag, transforms, and tone-curve
  construction.

## 12. Out of scope / non-goals

The following are deliberately **not** part of TrimPhoto and should not be
added without revisiting this spec:

- **No multi-image / batch processing.** The app edits a single image, given
  on the command line or picked in the launch chooser (§2); there is no
  queue, folder scan, or bulk resize/convert.
- **No undo / redo history.** Operations write straight to disk (in place or to
  a new file); there is no edit stack, so a save cannot be undone from within
  the app.

## 13. License

- The project is licensed **GPL-3.0-or-later**; the full text lives in
  `LICENSE`, and the license applies to the project as a whole. Source files
  deliberately carry **no per-file license headers**.
- The linked crates were audited for compatibility (171 crates at the time of
  writing): every one is permissively licensed — MIT, Apache-2.0 (incl. the
  LLVM exception), BSD-2/3-Clause, Zlib, 0BSD, CC0, Unlicense, Unicode-3.0 —
  or offers a permissive option inside a multiple license. The GTK4 /
  libadwaita Rust bindings are MIT; the system GTK4 / libadwaita libraries
  they link against dynamically are LGPL-2.1-or-later, which is compatible.
  The color-management library lcms2 is MIT-style licensed; the vendored
  `vendor/lcms2` bindings are project code (GPL-3.0-or-later, like the rest
  of the tree). Nothing in the tree is GPL-2.0-only or AGPL.
