# Changelog

## 0.2.1 — 2026-12-30

- **Nautilus: a single "Edit with TrimPhoto" entry for the whole selection** —
  selecting several PNG/JPEG files shows one menu item that opens them all,
  rather than one entry per file. The extension now installs under the data
  directory (`/usr/share/nautilus-python/extensions/`), matching the RPM and
  `make install`.

## 0.2.0 — 2026-12-24

- **More resize presets:** a popover beside 1:1/½/¼ with three fit-in-box
  presets (640×480, 1280×720, 1920×1080), labelled to the image's
  orientation; with proportions on the image shrinks (never grows) into the
  oriented box, with proportions off the box's numbers apply exactly
  (SPEC §3).

## 0.1.0 — 2026-12-24

- **The Saving… bar no longer sits still during the encode:** the encode
  stage fills monotonically — flushed bytes where the encoder emits them
  incrementally, else a pixel-calibrated time ramp — capped at 90 %, and the
  write completes it to 100 % (SPEC §8).
- **The preview bar names every phase and the handoff:** the preview build
  reads **Preparing preview…**, and a superseded run winding down reads
  **Restarting…** instead of pulsating a stage about to be discarded
  (SPEC §8).
- **Cancellation lands inside the preview build:** checks between the
  display-referred transform, the pixel→cairo conversion and the premultiply
  let a superseded worker wind down within one substep on large images
  (SPEC §8); the lane gains a supersession oracle — the newest controls win.
- **Quitting no longer waits on a preview pipeline:** closing the window
  cancels the in-flight worker and closes at once; only an in-flight save
  defers exit, and a quit requested mid-save is honoured when it completes
  (SPEC §4/§8).
- **Crop stepping on large images stays responsive:** redraws with an
  unchanged view transform blit a cached raster of the preview instead of
  re-scaling the full image every frame — that scaled blit was the per-step
  cost, proportional to source pixels (SPEC §8).
- **Revealing an image no longer freezes the UI:** the display-referred
  transform and the pixel→cairo surface build moved onto the load/pipeline
  worker; the UI thread swaps the prepared pixmap in, so the "Loading…" bar
  to first-paint hand-off is seamless (SPEC §8).
- **No stacked preview workers:** a burst of control changes no longer starts
  a new pipeline on top of a winding-down one — the schedule gate waits for
  both the quiet period and the previous worker's exit — and the worker runs
  at reduced priority so an in-flight stage no longer starves the UI thread
  (SPEC §8).
- **In-loop cancellation:** the profiled resize polls the cancel flag inside
  its own per-pixel loops (unpack, premultiply, output, repack), so a cancel
  lands mid-resize instead of only at a stage boundary (SPEC §8).
- **Save no longer freezes the window:** the commit's encode and color-profile
  embedding moved off the UI thread into the commit worker; the determinate
  "Saving…" bar now spans encode + write and the app stays responsive through
  a large-image save (SPEC §8).
- **Pipeline scheduling:** the control-change coalescing window grows from
  150 ms to **550 ms** — never less than the agreed 200 ms floor, and long
  enough to outlast the spin-button auto-repeat initial delay (~500 ms), so
  holding an increment button or dragging a slider never dispatches a preview
  per event — and a cancelled run's late result can no longer land: it
  neither flickers the bar off nor re-enables Save / Save as, which now
  enable only after a pipeline succeeds with the current controls
  (SPEC §4/§8).
- **Progress bar:** dropped the semitransparent dark pill drawn behind the
  bar's label — the track's own dark, near-opaque fill already provides the
  label's contrast (SPEC §8).
- **Estimated size tile** below the JPEG quality slider (Convert): a live
  prediction of the saved file's size in humanized bytes (`789 bytes`,
  `456.78 KiB`, `12.34 MiB`), computed on the preview worker by proxy-encoding
  a ≤384 px thumbnail at the effective format/quality and scaling by the pixel
  ratio (SPEC §3/§7).
- **Wide-gamut color management (Option B)**: opened images get
  their color space detected from the file (JPEG `APP2 ICC_PROFILE` /
  EXIF `ColorSpace` fallback, PNG `iCCP`, sRGB assumed otherwise); profiled
  sources resample through their own ICC profile — lcms2 via the vendored
  `vendor/lcms2` bindings, a SPEC §11 exception — in linear light in the
  file's primaries, previews are converted to sRGB for the display-referred
  cairo surface, and saves re-embed the source profile (JPEG `APP2`, PNG
  `iCCP`). Profile-free sources keep the byte-identical sRGB fast path. The
  color-state GL carrier isn't reachable through gtk4-rs 0.11.5 — probe +
  seam in `src/display.rs`, carrier + Option-C reimplementation tracked in
  TODO.md (doc/ColorFidelity.md).
- End-to-end color fixture tests (`tests/color_fixture.rs`): synthetic
  Display P3 / Adobe RGB files — profiles built with lcms2, real containers,
  no user data — run the whole pipeline (detect → managed resize → display
  preview → save → re-detect), including a mutation-verified transfer-
  function fingerprint (gamma-2.2 midtone ≈186 vs sRGB ≈188) that fails
  loudly if the managed path degrades to "treat everything as sRGB".
- README: a wide-color-gamut/HDR note under Using TrimPhoto (wide gamut is
  color-managed; HDR opens but previews and saves as SDR until gain-map
  support lands), the WYSIWYG sentence in the intro, and `lcms2-devel` added
  to the from-source build requirements.
- Resizing now filters in **linear light with premultiplied alpha** (sRGB
  decoded before the filter, re-encoded after; 16-bit sources stay 16-bit;
  1:1 is the byte-identical identity), so reductions no longer darken
  midtones and transparent pixels' garbage RGB can no longer bleed into
  opaque ones; unit-tested — a black/white checkerboard must re-encode to
  ≈188, not the ≈128 gamma-space averaging gives (doc/ColorFidelity.md).
- Opening a PNG no longer arms Convert at load: the format combo is seeded
  with the source's own format (Convert's "off" state), so Save stays
  insensitive and the "Saves as" tile stays hidden until the user really
  picks another format. Found by the new headless e2e lane.
- New headless GUI e2e lane (`make test-gui`): drives the real binary under
  Xvfb/Xephyr with a private D-Bus + AT-SPI stack through its accessibility
  tree — Save gating, rotate+save round-trip (the file on disk is the
  oracle) and the read-only-save error path;
  `scripts/check-gui-e2e-deps.sh` gates on the system packages and prints
  the `dnf install` line for anything missing.
- GEGL evaluated and **deferred**: the Rust bindings exist on crates.io but
  are not packaged for Fedora, the app's fixed linear pipeline needs none of
  GEGL's graph machinery, and its color-accuracy win landed natively
  instead. Evidence, cost and revisit criteria in doc/GEGL.md; SPEC §11
  records the decision.
- Pinch-to-zoom wiring code-verified against SPEC §6 (centroid zoom, wheel-
  identical clamping, suspended during crop selection) and the physical
  touchpad check documented step by step in doc/Development.md — the one
  open to-do item, since no headless harness can synthesise touch events.

- Clicking a Rotate / Flip degree button no longer crashes the app: the
  accumulated-rotation update borrowed the same RefCell on both sides of one
  assignment and panicked ("already borrowed").
- Trying to pan in fit view now pops a toast explaining that zooming in or out
  comes first, instead of silently ignoring the drag; pinch is unaffected.
- The crop lasso measures on the preview as displayed and composes with the
  current insets, so re-picking crops the cropped view; a Reset crop button
  beside the region picker zeroes the insets.
- Operation rows no longer carry checkboxes: an operation runs exactly when
  its controls are off-default (Crop insets, resize vs the base, a rotation,
  a flip, or Convert away from the source format/quality), every row is
  disclosed by default, the resize reset preset is labelled 1:1, and PNG
  always compresses at maximum effort (no slider).
- Rotate and Flip are separate operations: Rotate is a mutually exclusive
  None/90°/180°/270° button group (depressed while selected, no
  accumulation), Flip keeps two independent toggles; each row's checkbox
  mirrors whether the operation is on (checking activates with a default,
  unchecking resets and collapses), and the Save buttons mirror the
  GActions' enabled state exactly — a gated-off Save is grey, never a blue
  dead click.
- The busy indicator is a rounded dark track with the pulse / fill drawn on
  it and the state label centred inside it in white bold (the bar measures
  itself around the text, ≈1.5 em tall): "Loading…" pulsating while decoding
  (the spinner is gone), the currently running operation ("Crop…",
  "Resize…", …) while a pipeline runs, and "Saving…" with a determinate
  0→100 % fill while writing; the pipeline reuses the decoded source in RAM
  and shares results by reference, so large images no longer freeze the app.
- Launched with no file argument (menu / desktop entry), the app now offers a
  file chooser — portal-backed when a portal is available; picking a non-PNG
  /JPEG file shows an "incompatible format" pop-up and the app exits once it
  is dismissed.
- Project licensed GPL-3.0-or-later: LICENSE file added, all 171 linked
  crates audited GPL-3-compatible, RPM ships the license.
- Initial release.