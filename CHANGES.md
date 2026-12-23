# Changelog

## Unreleased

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