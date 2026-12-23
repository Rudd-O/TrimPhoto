#!/usr/bin/env bash
# Take a screenshot of TrimPhoto under a throwaway nested X server.
#
#   scripts/screenshot.sh [output.png] [image-to-open]
#
# Brings up a nested X server on a private display — Xephyr nested under the
# current DISPLAY when there is one (the usual dev box), otherwise a plain
# Xvfb (headless / CI) — launches TrimPhoto on it, waits for its window,
# captures exactly that window, then tears the server and app down. Safe to
# run repeatedly; everything it starts is cleaned up on exit.
#
#   TRIMPHOTO_SHOT_DISPLAY   display to use        (default :96)
#   TRIMPHOTO_SHOT_WIDTH     nested screen width   (default 1100)
#   TRIMPHOTO_SHOT_HEIGHT    nested screen height  (default 760)
#   TRIMPHOTO_PARENT_DISPLAY parent for Xephyr     (default: $DISPLAY)
#   TRIMPHOTO_FORCE_XVFB=1   force Xvfb even when a parent DISPLAY exists
#   TRIMPHOTO_SHOT_OPS=1     also nudge the Crop inset so the shot shows work
#   TRIMPHOTO_SHOT_OPS_SETTLE seconds to wait for that pipeline to land
#                      (default 30; raise it for large photos / slow builds)
#   TRIMPHOTO_SHOT_SETTLE    max seconds to wait for the window to paint and
#                      the image load (default 8; raise for large photos)
set -u

REPO="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$REPO/doc/screenshot.png}"
IMAGE="${2:-$REPO/tests/fixtures/sample.png}"
DISP="${TRIMPHOTO_SHOT_DISPLAY:-:96}"
W="${TRIMPHOTO_SHOT_WIDTH:-1100}"
H="${TRIMPHOTO_SHOT_HEIGHT:-760}"
XLOG="$(mktemp)"
APPLOG="$(mktemp)"

APP_PID=""
X_PID=""
cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null
    [ -n "$X_PID" ] && kill "$X_PID" 2>/dev/null
    wait 2>/dev/null || true
    rm -f "$XLOG" "$APPLOG"
}
trap cleanup EXIT

# ---- throwaway X server -----------------------------------------------------
PARENT="${TRIMPHOTO_PARENT_DISPLAY:-${DISPLAY:-}}"
if [ -z "${TRIMPHOTO_FORCE_XVFB:-}" ] && [ -n "$PARENT" ] && command -v Xephyr >/dev/null 2>&1; then
    # Xephyr is a *nested* server: it renders into a window on its PARENT
    # display, so it must be launched with DISPLAY=<parent>.
    echo "using Xephyr nested under $PARENT on $DISP (${W}x${H})"
    env DISPLAY="$PARENT" Xephyr "$DISP" -screen "${W}x${H}" -ac >"$XLOG" 2>&1 &
    X_PID=$!
else
    # NB: Xvfb wants "-screen <number> <geometry>", not "-screen <geometry>".
    echo "using Xvfb (headless) on $DISP (${W}x${H})"
    Xvfb "$DISP" -screen 0 "${W}x${H}x24" >"$XLOG" 2>&1 &
    X_PID=$!
fi
export DISPLAY="$DISP"

for _ in $(seq 1 40); do
    xdpyinfo >/dev/null 2>&1 && break
    sleep 0.25
done
if ! xdpyinfo >/dev/null 2>&1; then
    echo "X server on $DISP never came up" >&2
    cat "$XLOG" >&2
    exit 1
fi

# ---- the app ----------------------------------------------------------------
GDK_BACKEND=x11 "$REPO/target/release/trimphoto" "$IMAGE" >"$APPLOG" 2>&1 &
APP_PID=$!

# The window title is the basename of the image that was opened.
WID=""
for _ in $(seq 1 60); do
    WID="$(xwininfo -root -tree 2>/dev/null \
        | grep -F "\"$(basename "$IMAGE")\"" | head -1 | awk '{print $1}')"
    [ -n "$WID" ] && break
    sleep 0.5
done
if [ -z "$WID" ]; then
    echo "TrimPhoto window for '$IMAGE' never appeared" >&2
    cat "$APPLOG" >&2
    exit 1
fi

# Wait for the window to paint and the async image load to finish: the
# spinner stack is replaced by the photo, so the preview centre stops being
# the near-uniform light background (stddev ~0.02) and jumps to real image
# content. Bump TRIMPHOTO_SHOT_SETTLE for large photos.
deadline=$((SECONDS + ${TRIMPHOTO_SHOT_SETTLE:-8}))
while [ "$SECONDS" -lt "$deadline" ]; do
    sd=$(import -window "$WID" png:- 2>/dev/null \
        | magick - -crop 400x300+450+250 +repage -format '%[fx:standard_deviation]' info:)
    if awk -v s="${sd:-0}" 'BEGIN{exit !(s > 0.08)}'; then
        break
    fi
    sleep 0.5
done
sleep 0.5

# Best-effort: XTEST synthetic clicks do not always land under Xvfb, so an
# operation-in-flight shot is optional.
if [ "${TRIMPHOTO_SHOT_OPS:-0}" = "1" ]; then
    # Nudge the Crop inset (the Right spinner's +, first row of the always-
    # disclosed pane) so the operation is active: the exclusion ghost shows
    # on the image and Save lights up.  The blue Save fill is the oracle
    # that the clicks took.
    for _attempt in 1 2 3; do
        for _ in $(seq 1 24); do
            xdotool mousemove --window "$WID" 272 351 click 1
        done
        sleep 0.8
        checked=$(import -window "$WID" png:- 2>/dev/null \
            | magick - -crop 24x24+933+11 +repage \
                -format '%[fx:(mean.b - mean.r) > 0.15 ? 1 : 0]' info:)
        [ "$checked" = "1" ] && break
    done
    sleep 0.4
    # The 1/2 preset kicks off the resize pipeline; poll the bottom strip
    # until the pulsating bar is gone so the shot shows the settled UI (Save
    # enabled), not the busy one. The busy track darkens the strip (mean
    # luminance well below the near-white window background); the bar's blue
    # pulses, so track darkness — not blue — is the oracle. Give up after
    # TRIMPHOTO_SHOT_OPS_SETTLE seconds and capture whatever we have.
    sleep 1.5
    deadline=$((SECONDS + ${TRIMPHOTO_SHOT_OPS_SETTLE:-30}))
    while [ "$SECONDS" -lt "$deadline" ]; do
        busy=$(import -window "$WID" png:- 2>/dev/null \
            | magick - -crop 260x16+420+710 +repage \
                -format '%[fx:mean < 0.9 ? 1 : 0]' info:)
        [ "$busy" = "0" ] && break
        sleep 0.5
    done
    sleep 0.3
fi

mkdir -p "$(dirname "$OUT")"
import -window "$WID" "$OUT"
echo "wrote $OUT (${W}x${H} on $DISP)"