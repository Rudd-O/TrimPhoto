"""Nautilus context-menu extension: "Edit with TrimPhoto" for PNG and JPEG."""

from gi.repository import Gio, GObject, Nautilus


class TrimPhotoMenuProvider(GObject.GObject, Nautilus.MenuProvider):
    """Context-menu entry for selected PNG/JPEG files."""

    MIME_TYPES = ("image/png", "image/jpeg")

    def __init__(self):
        super().__init__()

    def get_file_items(self, files):
        image_files = [f for f in files if f.get_mime_type() in self.MIME_TYPES]
        if not image_files:
            return []

        item = Nautilus.MenuItem(
            name="TrimPhoto::EditWithTrimPhoto",
            label="Edit with TrimPhoto",
        )
        item.connect("activate", self.on_activate, image_files)
        return [item]

    def get_background_items(self, _current_folder):
        return []

    def on_activate(self, _menu, files):
        for file in files:
            location = file.get_location()
            if location:
                Gio.Subprocess.new(
                    ["trimphoto", location.get_uri()],
                    Gio.SubprocessFlags.NONE,
                )
