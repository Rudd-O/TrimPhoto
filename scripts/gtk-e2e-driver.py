#!/usr/bin/env python3
"""AT-SPI driver for the trimphoto headless e2e harness.

One command per process invocation (the shell harness calls `drv <cmd>`), so a
hang in one step cannot poison the next. Widgets are found by role + accessible
name; enabled/disabled is the SENSITIVE state, which is theme-independent.

Commands: wait-app | save-state | wait-save-state | click-button | labels |
          dump | toast-ready | chooser-ready | chooser-filter |
          chooser-set-path | chooser-confirm | chooser-gone | popup-ready |
          popup-close | apps | bounds | wait-pane-ready | bar-state | wait-bar |
          wait-bar-gone | bar-watch
"""
import os
import re
import subprocess
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

APP = "trimphoto"

# The launch chooser's title and the roles it may wear: the portal's backend
# exposes a 'file chooser', GTK's own in-process dialog a 'dialog'.
CHOOSER_TITLE = "Open Image"
CHOOSER_ROLES = ("file chooser", "dialog", "frame", "window")


def nodes(root):
    # A node can vanish mid-scan (a killed instance's registration, or a
    # widget torn down between calls): skip whatever cannot be read instead
    # of poisoning the whole command.
    stack = [root]
    out = []
    while stack:
        n = stack.pop()
        if n is None:
            continue
        out.append(n)
        try:
            count = n.get_child_count()
            for i in range(count):
                stack.append(n.get_child_at_index(i))
        except Exception:
            continue
    return out


def find_app(sub=APP):
    Atspi.init()
    desktop = Atspi.get_desktop(0)
    for _ in range(60):
        for i in range(desktop.get_child_count()):
            c = desktop.get_child_at_index(i)
            if c and sub in (c.get_name() or "").lower():
                return c
        time.sleep(1)
    return None


def frame():
    # Every trimphoto registration on the bus, not just the first: a killed
    # instance's registration can linger mid-scan and must not shadow the
    # live window.  Polls while the app boots (a frame takes a beat to
    # register).
    for _ in range(60):
        d = desktop()
        for i in range(d.get_child_count()):
            c = d.get_child_at_index(i)
            if c is None or APP not in (c.get_name() or "").lower():
                continue
            for n in nodes(c):
                try:
                    if n.get_role_name() == "frame":
                        return n
                except Exception:
                    continue
        time.sleep(1)
    return None


def by_role_name(root, role, name):
    for n in nodes(root):
        try:
            if n.get_role_name() == role and (n.get_name() or "") == name:
                return n
        except Exception:
            continue
    return None


def sensitive(n):
    try:
        return n.get_state_set().contains(Atspi.StateType.SENSITIVE)
    except Exception:
        return False


def desktop():
    Atspi.init()
    return Atspi.get_desktop(0)


def chooser_root(wait=60):
    """The launch chooser, wherever it lives: the portal's process or the
    app's own dialog.  Matched by role and title, not by process.  wait=0
    gives a single scan, for "is it gone yet" checks."""
    d = desktop()
    for _ in range(max(wait, 1)):
        for i in range(d.get_child_count()):
            for n in nodes(d.get_child_at_index(i)):
                if n.get_role_name() in CHOOSER_ROLES and n.get_name() == CHOOSER_TITLE:
                    return n
        if wait == 0:
            return None
        time.sleep(1)
    return None


def set_text(node, text):
    Atspi.EditableText.set_text_contents(node, text)
    got = Atspi.Text.get_text(node, 0, -1)
    return got == text


def click(node):
    Atspi.Action.do_action(node, 0)


def action_index(node, want):
    for i in range(Atspi.Action.get_n_actions(node)):
        if Atspi.Action.get_action_name(node, i) == want:
            return i
    return -1


def location_entry(root):
    """The chooser's path entry: the text node under the 'Location Layer'
    (the portal's), or the focused text node.  Falls back to nothing — the
    in-process dialog hides its entry until Ctrl+L opens it, and grabbing
    the first text widget would hit a search entry and eat the path."""
    cands = [n for n in nodes(root) if n.get_role_name() in ("text", "entry", "password text")]
    for n in cands:
        p = n.get_parent()
        if p is not None and p.get_name() == "Location Layer":
            return n
    for n in cands:
        try:
            if n.get_state_set().contains(Atspi.StateType.FOCUSED):
                return n
        except Exception:
            pass
    return None


def open_path_entry_with_shortcut(root):
    """GTK's in-process dialog exposes no path entry until its Ctrl+L
    shortcut opens it; one synthetic shortcut key is far sturdier than typing
    or coordinates, and it is the documented way."""
    try:
        out = subprocess.run(
            ["xdotool", "search", "--name", CHOOSER_TITLE],
            capture_output=True,
            text=True,
            timeout=10,
        )
        parts = out.stdout.split()
        wid = parts[0] if parts else None
        if wid is None:
            return None
        # A real key event to the focused window (XTEST): synthetic XSendEvent
        # events are ignored by GTK, and --window alone would send exactly those.
        subprocess.run(["xdotool", "windowfocus", wid], capture_output=True, timeout=10)
        subprocess.run(["xdotool", "key", "ctrl+l"], capture_output=True, timeout=10)
    except Exception:
        return None
    # The entry appears a beat after the key; poll the tree for it.
    for _ in range(10):
        entry = location_entry(root)
        if entry is not None:
            return entry
        time.sleep(0.5)
    return None


def find_button(root, name):
    for n in nodes(root):
        try:
            if (
                n.get_role_name() in ("button", "toggle button")
                and (n.get_name() or "") == name
            ):
                return n
        except Exception:
            continue
    return None


def find_label_containing(root, needle):
    for n in nodes(root):
        if n.get_role_name() == "label" and needle.lower() in (n.get_name() or "").lower():
            return n
    return None


def _in_button(n):
    """True when the node sits inside a button or toggle button.  Bar
    labels must never be identified by a button's own text: a MenuButton
    labelled with a trailing ellipsis would otherwise masquerade as the
    progress bar (SPEC §8) forever."""
    p = n.get_parent()
    while p is not None:
        try:
            if p.get_role_name() in ("button", "toggle button"):
                return True
        except Exception:
            pass
        try:
            p = p.get_parent()
        except Exception:
            p = None
    return False


def bar_label(root):
    """The progress bar's label (SPEC §8): a SHOWING label ending in the
    ellipsis the bar's stage / state labels carry, and not owned by a
    button.  None when the bar is hidden — visibility is the SHOWING
    state, which is theme-independent."""
    if root is None:
        return None
    for n in nodes(root):
        try:
            if n.get_role_name() != "label":
                continue
            name = n.get_name() or ""
            if (
                name.endswith("…")
                and n.get_state_set().contains(Atspi.StateType.SHOWING)
                and not _in_button(n)
            ):
                return name
        except Exception:
            continue
    return None


def die(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "dump"
    if cmd == "wait-app":
        sys.exit(0 if frame() is not None else 1)
    if cmd == "save-state":
        f = frame()
        b = by_role_name(f, "button", "Save") if f else None
        if b is None:
            print("missing")
        else:
            print("sensitive" if sensitive(b) else "insensitive")
        return
    if cmd == "wait-save-state":
        # Poll until the Save button reaches the wanted sensitivity (the
        # preview pipeline + 200 ms coalescing window sit between a control
        # change and the gating update, so a fixed sleep is a race).
        want = sys.argv[2]
        timeout = float(sys.argv[3]) if len(sys.argv) > 3 else 30.0
        state = "missing"
        deadline = time.time() + timeout
        while time.time() < deadline:
            f = frame()
            b = by_role_name(f, "button", "Save") if f else None
            state = "missing" if b is None else ("sensitive" if sensitive(b) else "insensitive")
            if state == want:
                sys.exit(0)
            time.sleep(0.25)
        die(f"Save never became {want!r} (last state: {state})")
    if cmd == "toast-ready":
        # Wait for any label (toasts render as labels in the a11y tree) whose
        # text contains the needle, anywhere on the bus.
        needle = sys.argv[2].lower()
        timeout = float(sys.argv[3]) if len(sys.argv) > 3 else 15.0
        d = desktop()
        deadline = time.time() + timeout
        while time.time() < deadline:
            for i in range(d.get_child_count()):
                if find_label_containing(d.get_child_at_index(i), needle):
                    sys.exit(0)
            time.sleep(0.25)
        die(f"no toast/label containing {needle!r} appeared")
    if cmd == "wait-pane-ready":
        # populate_after_load sets the dimension subtitle ("3000 × 2000 px")
        # on the title and the Cropped-size tile; before it lands the title
        # still reads "Loading…".  This is the load-complete oracle — robust
        # to how fast the decode was, unlike waiting for the bar to rise.
        timeout = float(sys.argv[2]) if len(sys.argv) > 2 else 30.0
        pat = re.compile(r"^\d+ × \d+ px$")
        deadline = time.time() + timeout
        while time.time() < deadline:
            f = frame()
            for n in nodes(f) if f is not None else []:
                try:
                    name = n.get_name() or ""
                    if (
                        n.get_role_name() == "label"
                        and pat.match(name)
                        and n.get_state_set().contains(Atspi.StateType.SHOWING)
                    ):
                        sys.exit(0)
                except Exception:
                    continue
            time.sleep(0.05)
        die("the pane never became ready (dimension subtitle never appeared)")
    if cmd == "apps":
        # Every trimphoto-ish application on the bus, one per line: a stale
        # or duplicate instance would silently hijack every other command.
        d = desktop()
        for i in range(d.get_child_count()):
            c = d.get_child_at_index(i)
            name = (c.get_name() or "") if c else ""
            if "trimphoto" in name.lower():
                print(name)
        return
    if cmd == "bar-state":
        print(bar_label(frame()) or "hidden")
        return
    if cmd == "wait-bar":
        # Poll until a SHOWING bar label containing the needle appears: the
        # bar's own a11y state is the oracle, not a sleep.
        needle = sys.argv[2].lower()
        timeout = float(sys.argv[3]) if len(sys.argv) > 3 else 15.0
        deadline = time.time() + timeout
        while time.time() < deadline:
            lbl = bar_label(frame())
            if lbl and needle in lbl.lower():
                sys.exit(0)
            time.sleep(0.05)
        die(f"the progress bar label {needle!r} never appeared")
    if cmd == "wait-bar-gone":
        timeout = float(sys.argv[2]) if len(sys.argv) > 2 else 15.0
        deadline = time.time() + timeout
        while time.time() < deadline:
            if bar_label(frame()) is None:
                sys.exit(0)
            time.sleep(0.05)
        die("the progress bar never hid")
    if cmd == "bar-watch":
        # Sample the bar every 50 ms for N seconds, one line per sample: lets
        # the shell assert what the bar did across a control change without
        # guessing timings.
        seconds = float(sys.argv[2]) if len(sys.argv) > 2 else 1.0
        deadline = time.time() + seconds
        while True:
            print(bar_label(frame()) or "hidden", flush=True)
            if time.time() >= deadline:
                sys.exit(0)
            time.sleep(0.05)
    if cmd == "click-button":
        name = sys.argv[2]
        f = frame()
        b = find_button(f, name) if f else None
        if b is None:
            die(f"no button named {name!r}")
        click(b)
        return
    if cmd == "bounds":
        # Screen-space extents of the first node with the given role/name:
        # for widgets whose a11y action is a no-op (a MenuButton's outer
        # node, say) the tests click these coordinates with xdotool instead.
        role = sys.argv[2]
        name = sys.argv[3]
        f = frame()
        for n in nodes(f) if f is not None else []:
            try:
                if n.get_role_name() == role and (n.get_name() or "") == name:
                    # Window-relative: on a WM-less nested display the SCREEN
                    # extents come back zero-origin, the window's do not.
                    # Callers add the window's own origin before clicking.
                    rect = n.get_extents(Atspi.CoordType.WINDOW)
                    # Unallocated wrapper nodes report empty extents; the
                    # allocated sibling (e.g. a MenuButton's inner toggle)
                    # is the one a pointer click can actually hit.
                    if rect.width <= 0 or rect.height <= 0:
                        continue
                    print(f"{rect.x} {rect.y} {rect.width} {rect.height}")
                    sys.exit(0)
            except Exception:
                continue
        die(f"no {role} named {name!r}")
    if cmd == "labels":
        f = frame()
        if f:
            for n in nodes(f):
                try:
                    if n.get_role_name() == "label":
                        print(n.get_name() or "")
                except Exception:
                    continue
        return
    if cmd == "dump":
        f = frame()
        if f:
            for n in nodes(f):
                try:
                    print(f"{n.get_role_name()} | {n.get_name()}")
                except Exception:
                    continue
        return
    if cmd == "chooser-ready":
        sys.exit(0 if chooser_root(int(sys.argv[2]) if len(sys.argv) > 2 else 60) else 1)
    if cmd == "chooser-filter":
        root = chooser_root(0)
        if root is None:
            die("no chooser on the desktop")
        combo = None
        for n in nodes(root):
            if n.get_role_name() in ("combo box", "push button"):
                combo = n
                break
        if combo is None:
            die("no filter combo in the chooser")
        click(combo)
        time.sleep(0.6)
        want = sys.argv[2]
        d = desktop()
        item = None
        for i in range(d.get_child_count()):
            for n in nodes(d.get_child_at_index(i)):
                if n.get_role_name() in ("menu item", "radio menu item", "check menu item") and (
                    n.get_name() or ""
                ) == want:
                    item = n
                    break
            if item:
                break
        if item is None:
            die(f"no '{want}' option in the chooser's filter menu")
        click(item)
        sys.exit(0)
    if cmd == "chooser-set-path":
        root = chooser_root()
        if root is None:
            die("no chooser on the desktop")
        entry = location_entry(root)
        if entry is None:
            entry = open_path_entry_with_shortcut(root)
        if entry is None:
            die("no location entry in the chooser")
        if not set_text(entry, sys.argv[2]):
            die("the chooser's location entry did not take the path")
        # Commit the path the way Enter would, so the confirm button applies
        # the typed file and not the one on screen.
        idx = action_index(entry, "activate")
        if idx >= 0:
            Atspi.Action.do_action(entry, idx)
            time.sleep(0.5)
        sys.exit(0)
    if cmd == "chooser-confirm":
        root = chooser_root(0)
        if root is None:
            # The location entry's activate already committed the choice;
            # a gone chooser is a successful confirm.
            sys.exit(0)
        btn = find_button(root, "Open")
        if btn is None:
            die("no Open button in the chooser")
        click(btn)
        sys.exit(0)
    if cmd == "chooser-gone":
        for _ in range(30):
            if chooser_root(0) is None:
                sys.exit(0)
            time.sleep(1)
        sys.exit(1)
    if cmd == "popup-ready":
        d = desktop()
        for _ in range(int(sys.argv[2]) if len(sys.argv) > 2 else 15):
            for i in range(d.get_child_count()):
                if find_label_containing(d.get_child_at_index(i), "incompatible format"):
                    sys.exit(0)
            time.sleep(1)
        sys.exit(1)
    if cmd == "popup-close":
        d = desktop()
        for _ in range(10):
            for i in range(d.get_child_count()):
                btn = find_button(d.get_child_at_index(i), "Close")
                if btn is not None:
                    click(btn)
                    sys.exit(0)
            time.sleep(0.5)
        die("no Close button on the pop-up")
    sys.exit(2)


if __name__ == "__main__":
    main()