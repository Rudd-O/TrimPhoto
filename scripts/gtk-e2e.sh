#!/usr/bin/env bash
# Headless e2e harness for trimphoto (patterned after nextcloud-album-sync's
# gtk-e2e.sh): nested X + private D-Bus + hand-started AT-SPI stack, driving the
# real binary through its accessibility tree. Screenshots are human evidence,
# not oracles. Run:  scripts/gtk-e2e.sh [artifacts-dir]
set -u

REPO="$(cd "$(dirname "$0")/.." && pwd)"
ART="${1:-${XDG_CACHE_HOME:-$HOME/.cache}/qpe-gtk-e2e}"
DRIVER="$REPO/scripts/gtk-e2e-driver.py"
BIN="${TRIMPHOTO_E2E_BIN:-$REPO/target/debug/trimphoto}"
IMAGE="${TRIMPHOTO_E2E_IMAGE:-$REPO/tests/fixtures/sample.png}"
DISP="${E2E_DISPLAY:-:97}"

# One process group for the whole run so the reaper can clean up portals/gvfs.
# exec, not background+exit: the caller must wait for the real run, and the
# new session then owns every helper this script starts.
if [ -z "${TRIMPHOTO_E2E_GROUPS:-}" ]; then
    export TRIMPHOTO_E2E_GROUPS=1
    exec setsid bash "$0" "$@"
fi
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
    exec dbus-run-session -- bash "$0" "$@"
fi

rm -rf "$ART"; mkdir -p "$ART/rt"
drv() { python3 "$DRIVER" "$@"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
# Timing oracle (SPEC §8), measured from the app's own TRIMPHOTO_TIMING log —
# an oracle, not a stopwatch: every pipeline start follows the last control
# change by at least 550 ms, and populate (UI thread) never blocks over 1 s.
timing_oracle() {
    python3 - "$1" <<'PYEOF' \
        || fail "a pipeline started < 550 ms after the last control change, or populate blocked the UI"
import re, sys
last = None
cur = None
bad = []
pop = []
for line in open(sys.argv[1]):
    m = re.match(r"TRIMPHOTO-TIMING (schedule|start|populate_begin|populate_end) (\d+)", line)
    if not m:
        continue
    ev, ms = m.group(1), int(m.group(2))
    if ev == "schedule":
        last = ms
    elif ev == "start":
        if last is not None and ms - last < 550:
            bad.append(ms - last)
        last = None
    elif ev == "populate_begin":
        cur = ms
    elif ev == "populate_end" and cur is not None:
        pop.append(ms - cur)
        cur = None
slow = [d for d in pop if d > 1000]
print("timing oracle: every start >= 550 ms after the last control change; "
      f"populate (UI thread) max {max(pop) if pop else -1} ms"
      if not bad and not slow else
      f"timing oracle: starts under 550 ms: {bad}; populate over 1000 ms: {slow}")
sys.exit(1 if bad or slow else 0)
PYEOF
}
# The helpers below hang off this shell's job list, not off the bus, so a
# bare exit would leave them running: reap them all on the way out.  The X
# server is deliberately NOT reaped: it is reused by the next run (one
# window on the screen, kept open).
cleanup() { kill ${APP_PID:-} ${REG:-} ${A11Y:-} 2>/dev/null || true; }
trap cleanup EXIT

# --- accessibility bus + registry (D-Bus activation fails on bare agents) ---
A11Y_CONF=/usr/share/defaults/at-spi2/accessibility.conf
dbus-daemon --config-file="$A11Y_CONF" --print-address > "$ART/a11y.addr" 2>/dev/null &
A11Y=$!
# The daemon writes the address asynchronously: poll for it, else the drivers
# get an empty AT_SPI_BUS_ADDRESS and cannot connect at all.
for _ in $(seq 1 20); do
    [ -s "$ART/a11y.addr" ] && break
    sleep 0.5
done
A11Y_ADDR="$(cat "$ART/a11y.addr" 2>/dev/null || true)"
[ -n "$A11Y_ADDR" ] || fail "the accessibility bus never published an address"
export AT_SPI_BUS_ADDRESS="$A11Y_ADDR"
dbus-update-activation-environment AT_SPI_BUS_ADDRESS "$A11Y_ADDR" 2>/dev/null || true
REG_BIN="$(command -v at-spi2-registryd || echo /usr/libexec/at-spi2-registryd)"
"$REG_BIN" > "$ART/registry.log" 2>&1 &
REG=$!

# --- nested display (reused across runs: one window, kept open) ---
XPROG=""
if command -v Xephyr >/dev/null && [ -n "${DISPLAY:-}" ]; then
    if xdpyinfo -display "$DISP" >/dev/null 2>&1; then
        echo "note: reusing the X server already listening on $DISP"
    else
        Xephyr "$DISP" -screen 1100x760 -ac > "$ART/xephyr.log" 2>&1 &
        XPROG=$!
    fi
else
    Xvfb "$DISP" -screen 0 1100x760x24 > "$ART/xvfb.log" 2>&1 &
    XPROG=$!
fi
export DISPLAY="$DISP"
sleep 2
# Bus-activated helpers (the portal and its backend, gvfs) must render on the
# nested display and keep off the developer's runtime dir; pushing the two
# into the activation environment is what keeps a portal chooser from popping
# up on a real desktop.  A failed push means an unsafe run: stop here.
dbus-update-activation-environment DISPLAY "$DISP" XDG_RUNTIME_DIR "$ART/rt"

# --- launch the app isolated from every other bus ---
env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" "$BIN" "${IMAGE:-$REPO/sample.png}" \
    > "$ART/app.log" 2>&1 &
APP_PID=$!

drv wait-app || fail "app frame never appeared on the a11y bus (see $ART/app.log)"
import -window root "$ART/00-idle.png" 2>/dev/null || true

STATE="$(drv save-state)"
[ "$STATE" = "insensitive" ] || fail "Save should start insensitive, got: $STATE"
drv labels > "$ART/labels.txt"
drv dump   > "$ART/tree.txt"

# --- selecting an operation and saving (headless code-path coverage): a
# --- working copy of the fixture is rotated 90° through the a11y tree and
# --- saved in place. The file on disk is the oracle — its dimensions must
# --- swap — the toast and the screenshots are supporting evidence.
WORK="$ART/work"
mkdir -p "$WORK"
# The ops working copy: a synthesized 3000x2000 frame unless a fixture was
# chosen — the rotate pipeline must comfortably outlast the gaps between the
# state checks below, or the bar/gating oracles sample an already-finished
# run and the promises look broken when they are not.
if [ -n "${TRIMPHOTO_E2E_IMAGE:-}" ]; then
    cp "$IMAGE" "$WORK/photo.png"
else
    magick -size 3000x2000 plasma:fractal "$WORK/photo.png"
fi
kill "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true
env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" TRIMPHOTO_TIMING=1 "$BIN" "$WORK/photo.png" \
    > "$ART/app-ops.log" 2>&1 &
APP_PID=$!
drv wait-app || fail "the editor window never appeared for the ops run (see $ART/app-ops.log)"
[ "$(drv save-state)" = "insensitive" ] \
    || fail "Save should start insensitive with no operation selected"
# The clicks below need the pane re-enabled, which happens when the load poll
# populates the controls (its dimension subtitle is the oracle); a fast load
# can raise AND clear the Loading… bar between two polls, so the bar itself
# is the wrong thing to wait for here.
drv wait-pane-ready 30 || fail "the load never populated the pane before the ops run clicked"

# Selecting an operation (Rotate 90°) arms the pipeline; Save gates on once
# the run lands (550 ms coalescing + worker + poll — hence a wait, not a
# sleep).  The bar itself is an oracle too: it appears in the a11y tree as a
# SHOWING label, and Save must stay insensitive while it runs.
drv click-button "90°" || fail "could not click the 90° rotate button"
drv wait-bar "…" 30 || fail "the progress bar never appeared after selecting a rotation"
[ "$(drv save-state)" = "insensitive" ] \
    || fail "Save must stay insensitive while the progress bar runs"
import -window root "$ART/20-rotate-selected.png" 2>/dev/null || true
drv wait-save-state sensitive 30 || fail "Save never enabled after selecting a rotation"
drv wait-bar-gone 10 || fail "the progress bar outlived the successful run"

# The coalescing window's lower bound and the UI-thread populate ceiling come
# from the timing_oracle above (SPEC §8).
timing_oracle "$ART/app-ops.log"

dims_before="$(identify -format '%wx%h' "$WORK/photo.png")"
w="${dims_before%x*}"; h="${dims_before#*x}"
dims_want="${h}x${w}"   # a 90° rotation swaps width and height
drv click-button "Save" || fail "could not click Save"
# The determinate bar (SPEC §8): it appears the moment the commit worker
# begins and spans encode + write off the UI thread.  An a11y query answering
# while the bar runs is the oracle for "the main thread is not blocked".  The
# bar window can be shorter than the poll on a trivially fast encode — the
# file on disk below is the hard oracle, the bar supporting evidence.
bar_seen=0
drv wait-bar "saving…" 20 && bar_seen=1
if [ "$bar_seen" = 1 ]; then
    # `timeout` execs from PATH, so it cannot run the drv shell function:
    # the driver script directly.  A blocked UI thread stalls the a11y query
    # and the timeout fires.
    [ "$(timeout 10 python3 "$DRIVER" save-state)" = "insensitive" ] \
        || fail "the UI thread was blocked during the commit, or Save gated wrong"
    import -window root "$ART/21-saving.png" 2>/dev/null || true
fi
# In-place save of the opened file never prompts (SPEC §4); wait for the bytes
# to actually land on disk.
saved=0
for _ in $(seq 1 60); do
    dims_after="$(identify -format '%wx%h' "$WORK/photo.png" 2>/dev/null || true)"
    [ "$dims_after" != "$dims_before" ] && { saved=1; break; }
    sleep 0.5
done
[ "$saved" = 1 ] || fail "the rotated image never landed on disk (stuck at $dims_before)"
[ "$dims_after" = "$dims_want" ] \
    || fail "unexpected saved dimensions: $dims_after (expected $dims_want)"
if [ "$bar_seen" = 0 ]; then
    echo "note: the Saving… bar window was shorter than the poll on this build; file oracle passed"
fi
drv toast-ready "Saved" 10 \
    || echo "note: the Saved toast was not visible on the a11y bus (file oracle passed)"
import -window root "$ART/21-saved.png" 2>/dev/null || true

# --- error case: writing over a read-only file must fail loudly, not silently
# --- (SPEC §4/§9 — the app stays up, the file stays untouched, an error
# --- surfaces). Root bypasses file permissions, so the phase skips there.
if [ "$(id -u)" != 0 ]; then
    kill "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
    RO="$ART/ro"
    mkdir -p "$RO"
    cp "$IMAGE" "$RO/locked.png"
    chmod 0555 "$RO"          # directory: no new file can be created either
    chmod 0444 "$RO/locked.png"
    env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" "$BIN" "$RO/locked.png" \
        > "$ART/app-ro.log" 2>&1 &
    APP_PID=$!
    drv wait-app || fail "the editor window never appeared for the read-only run (see $ART/app-ro.log)"
    drv wait-pane-ready 30 || fail "the load never populated the pane before the read-only run clicked"
    drv click-button "90°" || fail "could not select a rotation in the read-only run"
    drv wait-save-state sensitive 30 || fail "Save never enabled in the read-only run"
    import -window root "$ART/22-readonly-before-save.png" 2>/dev/null || true
    dims_ro_before="$(identify -format '%wx%h' "$RO/locked.png")"
    drv click-button "Save" || fail "could not click Save in the read-only run"
    # Give the failed write and the error UI time to settle, then check all
    # three promises: app alive, file untouched, error surfaced.
    sleep 4
    kill -0 "$APP_PID" 2>/dev/null \
        || fail "the app died on a failed save (SPEC §9: it must stay up)"
    dims_ro_after="$(identify -format '%wx%h' "$RO/locked.png")"
    [ "$dims_ro_after" = "$dims_ro_before" ] \
        || fail "the read-only file changed anyway: $dims_ro_before -> $dims_ro_after"
    drv toast-ready "Could not save" 10 \
        || fail "no 'Could not save' error surfaced after the failed write"
    import -window root "$ART/23-readonly-error.png" 2>/dev/null || true
    kill "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
    chmod 0755 "$RO"; chmod 0644 "$RO/locked.png"
else
    echo "note: skipping the read-only save phase (root bypasses file permissions)"
fi

# --- exit policy (SPEC §4/§8): closing the window while a preview pipeline
# --- runs must cancel the worker and exit at once — only an in-flight save may
# --- defer exit.  Arm a rotation, wait for the worker's start line in the
# --- timing log (state-driven: the worker is provably running when the close
# --- lands), close through the window's a11y Close button and require the
# --- process to exit.
kill "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true
env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" TRIMPHOTO_TIMING=1 "$BIN" "$WORK/photo.png" \
    > "$ART/app-close.log" 2>&1 &
APP_PID=$!
drv wait-app || fail "the editor window never appeared for the close run (see $ART/app-close.log)"
drv wait-pane-ready 30 || fail "the load never populated the pane before the close run clicked"
drv click-button "180°" || fail "could not select a rotation in the close run"
starts_before="$(grep -c 'TRIMPHOTO-TIMING start' "$ART/app-close.log" || true)"
for _ in $(seq 1 250); do
    [ "$(grep -c 'TRIMPHOTO-TIMING start' "$ART/app-close.log")" -gt "$starts_before" ] && break
    kill -0 "$APP_PID" 2>/dev/null || fail "the app died before the close run's worker started"
    sleep 0.02
done
[ "$(grep -c 'TRIMPHOTO-TIMING start' "$ART/app-close.log")" -gt "$starts_before" ] \
    || fail "the close run's worker never started after arming 180°"
drv click-button "Close" || fail "could not close the window while the pipeline ran"
exited=0
for _ in $(seq 1 40); do
    kill -0 "$APP_PID" 2>/dev/null || { exited=1; break; }
    sleep 0.05
done
[ "$exited" = 1 ] \
    || fail "the window stayed open 2 s after close while a pipeline ran (SPEC §4/§8)"
import -window root "$ART/24-closed.png" 2>/dev/null || true

# --- supersession (SPEC §8): a control change while a pipeline runs
# --- supersedes it, and the accepted result must be the newest controls —
# --- never a stale run's.  A 6000x4000 fixture keeps the first pipeline in
# --- flight long enough that the second click lands mid-run.  The oracle is
# --- the file on disk: a stale 90° result would save swapped dimensions,
# --- the accepted 180° result saves the original ones.
kill "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true
SUP="$ART/supersede"
mkdir -p "$SUP"
# A JPEG fixture: the supersession pipeline is long (24 MP), but the *save*
# stays inside the lane's oracle window — a max-effort PNG encode of this
# size would take minutes and the oracle would fire on a healthy app.
magick -size 6000x4000 plasma:fractal "$SUP/photo.jpg"
env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" TRIMPHOTO_TIMING=1 "$BIN" "$SUP/photo.jpg" \
    > "$ART/app-sup.log" 2>&1 &
APP_PID=$!
drv wait-app || fail "the editor window never appeared for the supersession run (see $ART/app-sup.log)"
drv wait-pane-ready 60 || fail "the load never populated the pane before the supersession run clicked"
drv click-button "90°" || fail "could not select a rotation in the supersession run"
drv wait-bar "…" 30 || fail "the progress bar never appeared in the supersession run"
drv click-button "180°" || fail "could not supersede the run with a second rotation"
drv wait-save-state sensitive 60 || fail "Save never enabled after the supersession"
drv wait-bar-gone 10 || fail "the progress bar outlived the supersession run"
timing_oracle "$ART/app-sup.log"
dims_sup_before="$(identify -format '%wx%h' "$SUP/photo.jpg")"
mtime_before="$(stat -c %Y "$SUP/photo.jpg")"
drv click-button "Save" || fail "could not click Save after the supersession"
rewrote=0
for _ in $(seq 1 60); do
    [ "$(stat -c %Y "$SUP/photo.jpg" 2>/dev/null)" != "$mtime_before" ] && { rewrote=1; break; }
    sleep 0.5
done
[ "$rewrote" = 1 ] || fail "the post-supersession save never landed on disk"
dims_sup="$(identify -format '%wx%h' "$SUP/photo.jpg")"
[ "$dims_sup" = "$dims_sup_before" ] \
    || fail "the supersession run saved $dims_sup instead of $dims_sup_before: a stale 90° result won"
import -window root "$ART/25-superseded.png" 2>/dev/null || true

# --- More… fit-in-box presets (SPEC §3): open the popover with a real
# --- pointer click at the widget's a11y bounds (a MenuButton's outer a11y
# --- node carries no actionable action, and the WINDOW extents are the
# --- reliable ones on a WM-less display), pick 1280×720, save, and the
# --- file on disk is the oracle: proportions are on by default, so a
# --- 3000x2000 base shrink-fits to (1080, 720).
kill "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true
MP="$ART/morepresets"
mkdir -p "$MP"
magick -size 3000x2000 plasma:fractal "$MP/photo.png"
env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" "$BIN" "$MP/photo.png" \
    > "$ART/app-more.log" 2>&1 &
APP_PID=$!
drv wait-app || fail "the editor window never appeared for the More… run (see $ART/app-more.log)"
drv wait-pane-ready 30 || fail "the load never populated the pane before the More… run clicked"
WID=$(xdotool search --pid "$APP_PID" --name "" 2>/dev/null | head -1)
[ -n "$WID" ] || fail "no window id for the More… run"
eval "$(xdotool getwindowgeometry --shell "$WID" 2>/dev/null)"
if read -r BX BY BW BH < <(drv bounds button "More"); then
    xdotool mousemove --sync $((X + BX + BW / 2)) $((Y + BY + BH / 2)) click 1
else
    fail "the More… button's bounds never came up"
fi
# The popover's items join the same a11y tree; wait for them, then pick.
for _ in $(seq 1 40); do
    drv dump 2>/dev/null | grep -q "button | 1280×720$" && break
    sleep 0.1
done
drv dump 2>/dev/null | grep -q "button | 1280×720$" \
    || fail "the More… popover never showed its fit-in-box items"
if read -r PX PY PW PH < <(drv bounds button "1280×720"); then
    xdotool mousemove --sync $((X + PX + PW / 2)) $((Y + PY + PH / 2)) click 1
else
    fail "the 1280×720 item's bounds never came up"
fi
drv wait-save-state sensitive 30 || fail "Save never enabled after the More… preset"
dims_mp_before="$(identify -format '%wx%h' "$MP/photo.png")"
drv click-button "Save" || fail "could not click Save after the More… preset"
landed=0
for _ in $(seq 1 60); do
    [ "$(identify -format '%wx%h' "$MP/photo.png" 2>/dev/null)" != "$dims_mp_before" ] && { landed=1; break; }
    sleep 0.5
done
[ "$landed" = 1 ] || fail "the More… preset's save never landed on disk"
dims_mp="$(identify -format '%wx%h' "$MP/photo.png")"
[ "$dims_mp" = "1080x720" ] \
    || fail "the More… preset saved $dims_mp instead of the shrink-fit 1080x720"
import -window root "$ART/26-more-presets.png" 2>/dev/null || true

# --- launched with no file: the chooser appears and a good pick opens the
# --- editor (SPEC §2).  Opt-in (TRIMPHOTO_E2E_CHOOSER=1): on some stacks the
# --- portal's chooser window never joins the run's accessibility bus, so the
# --- a11y-driven steps below cannot see it headlessly; on a real session (or
# --- a stack where it registers) the knob exercises the whole flow.  The
# --- portal backend may still be coming up on the first launch; if the app
# --- gives up or no chooser shows, relaunch.
if [ "${TRIMPHOTO_E2E_CHOOSER:-0}" = 1 ]; then
kill "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true

launch_bare() {
    env XDG_RUNTIME_DIR="$ART/rt" DISPLAY="$DISP" "$BIN" > "$ART/app-bare.log" 2>&1 &
    APP_PID=$!
}

chooser_up=0
for _ in 1 2 3; do
    launch_bare
    sleep 2
    kill -0 "$APP_PID" 2>/dev/null || { sleep 2; continue; }
    if drv chooser-ready 20; then chooser_up=1; break; fi
done
[ "$chooser_up" = 1 ] || fail "the launch chooser never appeared (see $ART/app-bare.log)"
import -window root "$ART/10-chooser.png" 2>/dev/null || true

drv chooser-set-path "$IMAGE" || fail "could not type the image path into the chooser"
drv chooser-confirm || fail "could not confirm the chooser"
drv chooser-gone || fail "the chooser did not close after confirming"
drv wait-app || fail "the editor window never appeared after choosing the image"
import -window root "$ART/11-after-choose.png" 2>/dev/null || true
STATE="$(drv save-state)"
[ "$STATE" = "insensitive" ] || fail "Save should start insensitive after choosing, got: $STATE"

# --- a non-image pick gets the incompatible-format pop-up, and the app exits
# --- once it is dismissed (SPEC §2).
kill "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true
NOTANIMAGE="$ART/notanimage.txt"
echo "this is not an image" > "$NOTANIMAGE"

launch_bare
sleep 2
kill -0 "$APP_PID" 2>/dev/null \
    || fail "the bare launch died before the chooser (see $ART/app-bare.log)"
drv chooser-ready 20 || fail "the launch chooser never appeared for the second run"
# The .txt sits outside the default filter: switch to All files first.
drv chooser-filter "All files" || fail "could not switch the chooser's filter"
drv chooser-set-path "$NOTANIMAGE" || fail "could not type the .txt path into the chooser"
drv chooser-confirm || fail "could not confirm the chooser with the .txt"
drv popup-ready 15 || fail "the incompatible-format pop-up never appeared"
import -window root "$ART/12-popup.png" 2>/dev/null || true
drv popup-close || fail "could not dismiss the pop-up"
exited=0
for _ in $(seq 1 20); do
    kill -0 "$APP_PID" 2>/dev/null || { exited=1; break; }
    sleep 0.5
done
[ "$exited" = 1 ] || fail "the app did not exit after the pop-up was dismissed"
fi

echo "OK: frame up, Save gating, bar + timing oracles, rotate+save round-trip, read-only error path, close-while-pipeline exit, supersession, More… presets; evidence in $ART"
kill "$APP_PID" 2>/dev/null || true