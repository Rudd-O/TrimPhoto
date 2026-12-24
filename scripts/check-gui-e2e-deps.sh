#!/usr/bin/env bash
# Dependency gate for the headless GUI e2e lane (scripts/gtk-e2e.sh).
#
# The lane drives the real GTK binary with no human and no session: a nested
# X server, a private D-Bus session and a hand-started AT-SPI stack. A bare
# agent or CI box needs a handful of system packages for that; this script
# checks they are all present and prints the exact dnf line for whatever is
# missing, so `make test-gui` fails fast with instructions instead of hanging
# inside the harness. Plain `cargo test` never needs any of this.
set -u

missing=0

have() { command -v "$1" >/dev/null 2>&1; }

check() { # check <description> <condition-already-evaluated>
    if [ "$2" -eq 0 ]; then
        echo "ok:      $1"
    else
        echo "MISSING: $1"
        missing=1
    fi
}

# A nested X server: Xvfb standalone, or Xephyr when a parent display exists.
have Xvfb; xvfb=$?
have Xephyr; xephyr=$?
check "Xvfb (xorg-x11-server-Xvfb) or Xephyr (xorg-x11-server-Xephyr)" \
    "$([ $xvfb -eq 0 ] || [ $xephyr -eq 0 ]; echo $?)"

# Private D-Bus session for the run (harness re-execs itself under it).
have dbus-run-session; check "dbus-run-session (dbus-daemon)" $?
have dbus-daemon; check "dbus-daemon (dbus-daemon)" $?
have dbus-update-activation-environment; check "dbus-update-activation-environment (dbus-tools)" $?

# Hand-started accessibility stack: registry daemon + bus policy + the
# Atspi GI bindings the python driver imports.
reg=1
have at-spi2-registryd && reg=0
[ -x /usr/libexec/at-spi2-registryd ] && reg=0
check "at-spi2-registryd (at-spi2-core)" $reg
[ -f /usr/share/defaults/at-spi2/accessibility.conf ]; check "AT-SPI bus policy (at-spi2-core)" $?
python3 -c "import gi; gi.require_version('Atspi', '2.0'); from gi.repository import Atspi" 2>/dev/null
check "python3 + Atspi GI bindings (python3-gobject, at-spi2-core)" $?

# Driver + evidence tooling.
have xdotool; check "xdotool (xdotool)" $?
have import; check "import (ImageMagick)" $?
have python3; check "python3" $?
have setsid; check "setsid (util-linux)" $?

if [ "$missing" -ne 0 ]; then
    cat >&2 <<'EOF'

The headless GUI e2e lane needs these packages (Fedora):

    sudo dnf install -y xorg-x11-server-Xvfb at-spi2-core python3-gobject \
        xdotool ImageMagick dbus-daemon dbus-tools util-linux

(Xephyr — xorg-x11-server-Xephyr — is optional: the harness falls back to
Xvfb when there is no parent display.)

Plain `cargo test` stays display-free and needs none of the above; only the
`make test-gui` lane does.
EOF
    exit 1
fi

echo "all headless GUI e2e dependencies present"