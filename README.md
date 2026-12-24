# TrimPhoto

A quick, single-window image editor for GNOME. Point TrimPhoto at a picture and
every change you make — resize, rotate, flip, convert — is previewed live, in
memory, before anything touches your disk. What you see is what you get — the
preview shows how the image file will look. One window, one tidy pane of
operations, one blue **Save** button.

![TrimPhoto editing a photo](doc/screenshot.png)

*TrimPhoto cropping a photo. (CC:BY FlickreviewR, [original](https://commons.wikimedia.org/wiki/File:Cute_dog.jpg))*

## Using TrimPhoto

TrimPhoto opens the image you give it (on the command line, or from your file
manager) and shows it full-window. Started from the app grid with no file, it
shows a file chooser instead; a pick it cannot open gets an **incompatible
format** notice and closes. The operations live in a pane on the left: each
one is active exactly when its settings differ from their defaults, and the
preview updates in real time. When
you're happy, **Save** writes the result — in place when the format isn't
changing, or to a new sibling file with a different extension when it is.

TrimPhoto is not limited to opening local files.  `sftp://`, `mtp://` and
other GVFS URIs are supported, so remote mounts work out of the box.

### Crop

Type how many pixels to cut from each edge, or press the
region button and drag a box on the image — the spinners fill themselves from
the box. The box is measured on the picture you see, so dragging again crops
the cropped view further; the refresh button beside the region button
(**Reset crop**) zeroes the insets and starts over from the whole image.
While you pick, zoom and pan are suspended and the rest of the image
dims so the band reads clearly; release to apply the selection, **Esc** to
cancel. The **Cropped size** tile shows what the result will be, and while
an inset is set the cut-off strips appear as semi-transparent ghosts around the
result so you can see what will disappear. Crop runs before every other
operation, so resize works on the cropped region.

### Resize

Set width and height. *Keep proportions* is on by default
and locks the aspect ratio; the **1:1 / ½ / ¼** buttons jump straight to a
fraction of the base size — the cropped size while insets are set — and
**1:1** is the reset that puts you back on it. The **More** button opens
three fit-in-box presets — 640×480, 1280×720 and 1920×1080 — labelled to
the image's orientation: with proportions on, the image shrinks into the
box (never grows); with proportions off, the box's numbers apply exactly.

### Rotate and flip

**Rotate** is a group of mutually exclusive buttons — **None**, **90°**,
**180°**, **270°** — the selected one stays depressed; **Flip** has two
independent toggle buttons to mirror the picture horizontally or vertically.
Neither has a checkbox: **None** and switching both flips off turn the
operation back off, and an operation at its defaults is simply skipped.

### Convert

Choose JPEG or PNG, then set quality (JPEG only — PNG always compresses at
maximum effort). The **Saves as** row shows the new file name you'll
get, and converting writes a sibling file so your original is left untouched.
Leaving Convert on the source's own format and quality skips it.

### Saving

**Save** (Ctrl+S) writes the previewed result. **Save as** (Ctrl+Shift+S) lets
you pick a name and folder; the file's extension chooses the format. If a save
would overwrite a file you didn't open, TrimPhoto asks first. Nothing is ever
written until you save — the preview is purely in memory.

### Wide color gamut and HDR

TrimPhoto reads the color space from the file itself — an embedded ICC
profile (Display P3, Adobe RGB, …) or, for JPEGs without one, the EXIF
color-space tag — resamples in the file's own color space, and re-embeds
the profile on save, so wide-gamut photos keep their colors through every
operation.

One caveat: the preview is rendered sRGB-referred. Colors outside the sRGB
gamut are compressed into it, and HDR (gain-map) images — which open fine —
are previewed and saved as SDR for now, since gain-map decoding is not
implemented yet. For HDR or very saturated content, then, the preview is an
approximation of what an HDR-capable viewer would show — on an SDR display
that headroom is beyond what the screen can show anyway.

### Zoom and pan

The preview is zoomable and pannable, and every gesture keeps your place:

- **Scroll wheel** zooms in and out about the pointer position.
- **Two-finger pinch** on a touchpad or touchscreen zooms about the pinch
  centroid.
- **Drag** pans the picture once you are zoomed past fit view (fit view always
  shows the whole image centred).  Trying to pan while fitted pops a toast
  telling you to zoom in or out first; the pinch gesture keeps working in
  every zoom mode.
- The header bar carries the view controls — **fit**, **zoom out**, **100%**
  (actual size) and **zoom in**, each with a tooltip.
- Zoom and pan survive edits: applying an operation never refits or resets the
  view, so you can compare before and after at the same magnification.

**F9** shows or hides the operations pane.

### Keyboard shortcuts

- **Ctrl+S** — Save
- **Ctrl+Shift+S** — Save as…
- **F9** — toggle the operations pane

## Installation

### Building a Fedora RPM

From a checkout, build a source RPM and rebuild it in a clean mock jail:

```sh
make srpm
mock -r /etc/mock/fedora-44-x86_64.cfg --rebuild trimphoto-*.src.rpm
```

Then install the produced RPMs — `trimphoto` for the app, and optionally
`trimphoto-nautilus` for the "Edit with TrimPhoto" context-menu entry:

```sh
sudo dnf install ./trimphoto-*.rpm ./trimphoto-nautilus-*.rpm
```

### From source

You need a Rust toolchain plus the GTK 4, libadwaita and Little CMS
development packages (`gtk4-devel`, `libadwaita-devel`, `lcms2-devel` on
Fedora).

```sh
cargo build --release              # or: make build
./target/release/trimphoto /path/to/photo.png
```

To install system-wide — binary, desktop launcher and the Nautilus extension:

```sh
make install                                  # into /usr/local
make install PREFIX=/usr                      # or anywhere you like
make install DESTDIR=/tmp/staging PREFIX=/usr # stage into a tree
# when you want to uninstall.
make uninstall
```
