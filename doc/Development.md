# TrimPhoto — development notes

This file captures the hard-won operational knowledge for running and
screenshotting the GUI in this repo. `AGENTS.md` is the normative project
guide; this is the "how do I actually get pixels on screen" companion.

## Build lore

- **`make clean` does not touch `target/`** — it only removes editor backups
  and stray tarballs/rpms. Cargo's per-profile caches (`target/debug`,
  `target/release`) and its clippy/test/build fingerprints are separate, so
  switching between `cargo build`, `cargo clippy`, `cargo test` and release
  builds recompiles the crate set each time; that is cargo's structure, not a
  wiped tree.

## Taking a screenshot

Use the script, not ad-hoc `xdotool`/`import` one-liners:

```sh
make screenshot                      # writes doc/screenshot.png
scripts/screenshot.sh out.png image  # explicit output / image
TRIMPHOTO_SHOT_OPS=1 scripts/screenshot.sh # also tick Resize + 1/2 (best-effort)
```

`scripts/screenshot.sh` brings up a throwaway nested X server, launches
TrimPhoto on it, waits for the window, captures exactly that window, and
tears everything down (app + X server) on exit via a `trap`. It is safe to run
repeatedly and never touches the user's real display except, for Xephyr, as a
nested window inside it.

Environment knobs: `TRIMPHOTO_SHOT_DISPLAY` (default `:96`), `TRIMPHOTO_SHOT_WIDTH` /
`TRIMPHOTO_SHOT_HEIGHT` (default `1100`×`760`, the app's default window size),
`TRIMPHOTO_PARENT_DISPLAY` (Xephyr's parent, defaults to `$DISPLAY`),
`TRIMPHOTO_FORCE_XVFB=1` (use Xvfb even when a parent display exists), and
`TRIMPHOTO_SHOT_SETTLE` (seconds to let the window paint and the async image load
finish; large photos need several), `TRIMPHOTO_SHOT_OPS=1` (tick Resize + ½ so
the shot shows a change in flight with Save enabled), and
`TRIMPHOTO_SHOT_OPS_SETTLE` (seconds to wait for that pipeline to land before
capturing). The README glamour shot uses `TRIMPHOTO_SHOT_OPS=1`.

## Display bringup lore (the parts that bite)

- **Never drive the user's real display (`:0`).** Use a throwaway nested
  display for anything visual.
- **Xephyr is a nested server.** It renders into a window on its *parent*
  display, so it must be started with `DISPLAY=<parent> Xephyr <disp> …`.
  Started with no parent (or a dead one) it never serves a display and any
  client hangs or fails with "unable to open display".
- **Xvfb is standalone** and needs no parent — use it when headless or when
  you don't want a window on anyone's screen. Note its syntax is
  `Xvfb <disp> -screen <number> <geometry>`; omitting the screen *number*
  makes it print its usage message and exit.
- **Give each throwaway server a unique display number** and clean up the
  server (and its `/tmp/.X11-unix` socket) when done; a stale or hung nested
  server makes every later `xwininfo`/`import` hang or report `BadWindow`.
- **Don't leave the app as a foreground child of a one-shot shell.** A GUI app
  that never exits keeps a shell (and any harness waiting on it) alive
  forever. The script kills app + server in an exit `trap`, so the invocation
  always returns.
- **Find the window by title.** The window title is the basename of the image
  that was opened; match it in `xwininfo -root -tree`.
- **`import -window ""` (empty/invalid id) produces a blank ~1-bit capture,**
  not an error you'd notice. Always resolve and check the window id before
  capturing; validate the output (a real shot is an 8-bit RGB PNG of the window
  size).
- **XTEST synthetic clicks may not register under Xvfb.** Clicking controls
  for an "operation in flight" shot is best-effort (`TRIMPHOTO_SHOT_OPS=1`); a clean
  idle shot is reliable.
- **Wait for the async load.** Capturing the instant the window maps gives a
  blank frame or the loading spinner; the decode runs on a worker thread. Use
  `TRIMPHOTO_SHOT_SETTLE` (several seconds for large photos) so the preview is on
  screen before `import` runs.
- **Size the nested screen to the window.** The app defaults to 1100×760;
  matching the nested screen to that keeps the capture tight.

## Related harnesses

- `scripts/gtk-e2e.sh` + `scripts/gtk-e2e-driver.py` — the headless
  accessibility/functional e2e harness (Xvfb + private D-Bus + AT-SPI).
  Screenshots there are evidence; assertions are AT-SPI queries.
- `cargo test` stays display-free; anything needing a display belongs in the
  harnesses above, not in the unit/integration suite.

## The headless GUI e2e lane (`make test-gui`)

`scripts/gtk-e2e.sh` drives the **real binary** with no human and no session:
a throwaway nested X server (Xephyr when a parent display exists, Xvfb
otherwise), a private D-Bus session, and a hand-started AT-SPI stack
(`at-spi2-registryd` + the bus policy from `/usr/share/defaults/at-spi2`),
then talks to the app through its accessibility tree with
`scripts/gtk-e2e-driver.py` (one driver command per process, so a hang in one
step cannot poison the next). What it covers:

- the frame comes up and **Save starts insensitive** (no operation selected);
- **selecting an operation** (Rotate 90° through the a11y tree) arms the
  pipeline and **Save gates on**; clicking **Save** writes the rotated result
  in place — the file's on-disk dimensions are the oracle (`identify`), the
  toast and screenshots are supporting evidence;
- the **error case**: opening a read-only file and saving must fail loudly —
  the app stays up (SPEC §9), the file is untouched, and a dismissable
  "Could not save …" error surfaces. Skipped automatically when running as
  root (root bypasses file permissions);
- opt-in (`TRIMPHOTO_E2E_CHOOSER=1`): the launch chooser flow and the
  incompatible-format pop-up (the portal's chooser window does not always
  join the run's private accessibility bus, hence the knob).

System packages the lane needs (the TODO called them out;
`scripts/check-gui-e2e-deps.sh` checks them and prints the `dnf` line for
whatever is missing, and `make test-gui` runs the check first):

| package | provides |
| --- | --- |
| `xorg-x11-server-Xvfb` | standalone nested display (or `xorg-x11-server-Xephyr` when a parent exists) |
| `at-spi2-core` | `at-spi2-registryd`, the accessibility bus policy, the Atspi typelib |
| `python3-gobject` | the GI bindings the AT-SPI driver imports |
| `xdotool` | XTEST key/click synthesis for the in-process chooser |
| `ImageMagick` | `import` for screenshot evidence, `identify` for file oracles |
| `dbus-daemon`, `dbus-tools`, `util-linux` | the private session bus and `setsid` |

Evidence lands in `$XDG_CACHE_HOME/qpe-gtk-e2e` (screenshots `00-idle`,
`20-rotate-selected`, `21-saved`, `22-readonly-before-save`,
`23-readonly-error`, plus `tree.txt`/`labels.txt` dumps of the a11y tree).

## Pinch-to-zoom: what is verified, and the hardware check that is not

The pinch maths (`PinchZoomTracker`, cumulative scale → per-event delta) is
unit-tested, and the wiring is code-verified: `GestureZoom::begin` resets the
tracker baseline, `scale_changed` applies each delta about
`bounding_box_center()` (falling back to the pointer, then the view centre),
the whole gesture is suspended while crop selection is on (SPEC §3/§6), and
the zoom goes through the same `zoom_by` as the wheel — so it is clamped to
0.02–32× and pivots on the centroid exactly like wheel zoom (SPEC §6).

What **cannot** be verified headlessly: no harness can synthesise touchpad
pinch events. AT-SPI exposes widgets and actions, not touch; XTEST fakes core
pointer/keyboard events only (no XI2 touch); GDK has no touch-emulation knob;
and injecting a virtual multi-touch device through `/dev/uinput` needs root
plus a libinput-driven X server — none of which a bare CI box has. So the
last step needs a human with a touchpad or touchscreen:

1. On a laptop, run TrimPhoto on any photo (a nested `Xephyr` window on your
   desktop works; or just run it normally).
2. Pinch **out** with two fingers on the trackpad: the view should zoom in
   **about the pinch centroid**, smoothly, clamped at 32× — same feel and
   limits as the scroll wheel.
3. Pinch **in**: zoom out about the centroid, down to 2%.
4. While zoomed in, pan by dragging: panning must track 1:1; in fit view a
   drag raises the one-per-drag "zoom in first" toast, and **pinch must still
   work there** (it is a separate gesture — SPEC §6).
5. Turn on crop selection (the region button): pinch must do nothing while
   the mode is on (SPEC §3/§6 suspend all zoom/pan).
6. Watch the pulse bar's label while a pipeline runs: the side-to-side sweep
   should read as a calm pulse at 60 Hz, not a flicker.

If any step misbehaves, the suspects in order are: the tracker baseline not
resetting on `begin` (unit-tested — check `PinchZoomTracker`), the centroid
falling back to the view centre because `bounding_box_center()` returns
`None` on your stack, or the `selecting` guard in the `scale_changed`
handler.
