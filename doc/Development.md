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
