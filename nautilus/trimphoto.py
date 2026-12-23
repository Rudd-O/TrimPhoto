"""Nautilus context-menu extension: "Edit with TrimPhoto" for PNG and JPEG.

Adds a single context-menu entry on image files whose MIME type is image/png or
image/jpeg; activating it launches the ``trimphoto`` binary on the selection.
Targets the classic nautilus-python ``MenuProvider`` API.
"""

import gi

try:
    gi.require_version("Nautilus", "4.0")
except ValueError:  # older nautilus-python namespace
    gi.require_version("Nautilus", "3.0")

from gi.repository import Gio, GObject, Nautilus


class TrimPhotoMenuProvider(GObject.GObject, Nautilus.MenuProvider):
    """One context-menu entry per selected PNG/JPEG file."""

    MIME_TYPES = ("image/png", "image/jpeg")

    def get_file_items(self, files):
        items = []
        for file in files:
            if file.get_mime_type() not in self.MIME_TYPES:
                continue
            item = Nautilus.MenuItem(
                name="TrimPhoto::EditWithTrimPhoto",
                label="Edit with TrimPhoto",
            )
            item.connect("activate", self.on_activate, file)
            items.append(item)
        return items

    def on_activate(self, _menu, file):
        Gio.Subprocess.new(
            ["trimphoto", file.get_location().get_uri()],
            Gio.SubprocessFlags.NONE,
        )