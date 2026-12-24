use adw::prelude::*;
use adw::{
    ActionRow, Application, ApplicationWindow, ComboRow, ExpanderRow, HeaderBar, OverlaySplitView,
    SpinRow, SwitchRow, Toast, ToastOverlay, WindowTitle,
};
use gtk::cairo;
use gtk::gio::prelude::{FileExt, OutputStreamExtManual};
use gtk::gio::{self, ApplicationFlags, File, FileCreateFlags};
use gtk::{
    Align, Box, Button, DrawingArea, EventControllerMotion, EventControllerScroll,
    EventControllerScrollFlags, FileDialog, FileFilter, GestureDrag, GestureZoom, Label, ListBox,
    Orientation, PolicyType, Scale, ScrolledWindow, SelectionMode, Stack, StringList, ToggleButton,
};
use gtk4 as gtk;
use image::{DynamicImage, GenericImageView, ImageFormat};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use trimphoto::color::{ImageColorSpace, embed_color_profile};
use trimphoto::editing::{
    EditResult, PinchZoomTracker, clamped_crop_insets, crop_image, encode_image,
    encode_image_streaming, estimate_encoded_size, fit_preset_target, flip_image, humanize_bytes,
    jpeg_quality_from_bytes, load_image_from_bytes, resize_image_managed,
    rgba_to_cairo_argb32_managed, rotate_image,
};

fn main() -> gtk::glib::ExitCode {
    let application = Application::builder()
        .application_id("com.rudd-o.TrimPhoto")
        .flags(ApplicationFlags::HANDLES_OPEN | ApplicationFlags::NON_UNIQUE)
        .build();

    application.connect_open(|app, files, _| {
        let Some(file) = files.first() else {
            eprintln!("usage: trimphoto <image-file-or-uri>");
            return;
        };
        // Present the window immediately; the image loads in the background.
        build_ui(app, file);
    });

    application.connect_activate(|app| {
        // No file argument (app grid / desktop entry): offer a file chooser
        // (SPEC §2).  FileDialog rides the xdg-desktop-portal chooser when a
        // portal is available and falls back to an in-process dialog
        // otherwise.  Two filters — compatible images plus All files — so an
        // incompatible file stays selectable "anyway"; the content gate in
        // the callback below then rejects it with the pop-up.
        let images = FileFilter::new();
        images.set_name(Some("PNG and JPEG images"));
        images.add_mime_type("image/png");
        images.add_mime_type("image/jpeg");
        images.add_pattern("*.png");
        images.add_pattern("*.jpg");
        images.add_pattern("*.jpeg");

        let all = FileFilter::new();
        all.set_name(Some("All files"));
        all.add_pattern("*");

        let filters = gio::ListStore::new::<FileFilter>();
        filters.append(&images);
        filters.append(&all);

        let dialog = FileDialog::builder()
            .title("Open Image")
            .accept_label("_Open")
            .filters(&filters)
            .default_filter(&images)
            .build();

        let app = app.clone();
        dialog.open(
            None::<&gtk::Window>,
            None::<&gio::Cancellable>,
            move |result| {
                let Ok(file) = result else {
                    // Cancelled (or the chooser itself failed): nothing to edit.
                    app.quit();
                    return;
                };
                // Judge by content, not by name (SPEC §2): the async content-type
                // query sniffs the file header — PNG or JPEG opens, anything else
                // gets the pop-up.  Async so a slow gvfs mount cannot stall the
                // UI, and no worker thread is needed for a header read.
                let app = app.clone();
                let file_for_gate = file.clone();
                file.query_info_async(
                    "standard::content-type",
                    gio::FileQueryInfoFlags::NONE,
                    gtk::glib::Priority::default(),
                    None::<&gio::Cancellable>,
                    move |info| {
                        // Content sniffed as PNG or JPEG (SPEC §2); a file that
                        // cannot be inspected counts as unsupported.
                        let supported = match &info {
                            Ok(file_info) => matches!(
                                file_info.content_type().as_deref(),
                                Some("image/png") | Some("image/jpeg")
                            ),
                            Err(_) => false,
                        };
                        if supported {
                            build_ui(&app, &file_for_gate);
                        } else {
                            show_incompatible_popup(&app, &file_for_gate);
                        }
                    },
                );
            },
        );
    });

    application.run()
}

/// A decoded image plus the bytes, format and detected color space it came
/// from, so the Convert sliders can be seeded from the source's own encoding
/// settings and the pipeline can color-manage (SPEC §2).
struct LoadedSource {
    image: DynamicImage,
    format: ImageFormat,
    bytes: Vec<u8>,
    /// The source's color space, detected once at open (SPEC §2): it
    /// travels with the decoded source for the whole session.
    color_space: ImageColorSpace,
}

fn load_image_file(file: &File) -> EditResult<LoadedSource> {
    let cancellable = gio::Cancellable::new();
    let (contents, _etag) = file
        .load_contents(Some(&cancellable))
        .map_err(|error| error.to_string())?;
    let (image, format) = load_image_from_bytes(&contents)?;
    let color_space = ImageColorSpace::detect(&contents, format);
    Ok(LoadedSource {
        image,
        format,
        bytes: contents.to_vec(),
        color_space,
    })
}

/// Load on a worker thread (kept off the UI thread so the bar can pulse).
fn load_from_uri(uri: &str) -> Result<LoadedSource, String> {
    let file = gio::File::for_uri(uri);
    load_image_file(&file).map_err(|error| error.to_string())
}

/// Pop-up for a file the chooser gate rejected (SPEC §2): it has an
/// incompatible format, and the app exits once the pop-up is dismissed — no
/// editor window is ever opened for it.
fn show_incompatible_popup(app: &Application, file: &gio::File) {
    let name = file_display_name(file);
    // The dialog's response callback is 'static, so it owns its app clone.
    let app = app.clone();
    let dialog = adw::AlertDialog::builder()
        .heading("Incompatible format")
        .body(format!(
            "\u{201c}{name}\u{201d} has an incompatible format. TrimPhoto can open PNG and JPEG images."
        ))
        .close_response("close")
        .build();
    dialog.add_responses(&[("close", "Close")]);
    dialog.choose(
        None::<&gtk::Widget>,
        None::<&gio::Cancellable>,
        move |_response| {
            app.quit();
        },
    );
}

/// Write `contents` to `file` in chunks, reporting the fraction written to
/// `progress`. Uses a GIO output stream so gvfs destinations work.
fn save_file_contents_with_progress(
    file: &File,
    contents: &[u8],
    progress: &std::sync::Arc<std::sync::Mutex<f64>>,
) -> EditResult<()> {
    let cancellable = gio::Cancellable::new();
    let output = file
        .replace(
            None,
            false,
            FileCreateFlags::REPLACE_DESTINATION,
            Some(&cancellable),
        )
        .map_err(|error| error.to_string())?;

    let total = contents.len().max(1);
    let mut written = 0usize;
    for chunk in contents.chunks(256 * 1024) {
        let (count, error) = output
            .write_all(chunk, Some(&cancellable))
            .map_err(|error| error.to_string())?;
        if let Some(error) = error {
            return Err(error.to_string().into());
        }
        written += count;
        *progress.lock().unwrap() = written as f64 / total as f64;
    }
    output
        .close(Some(&cancellable))
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum ZoomMode {
    Fit,
    Manual,
}

/// Cached preview raster: the surface generation the pixmap was rendered
/// from + the view transform + the area size + the rendered pixmap.
type RasterCache = (u64, f64, f64, f64, i32, i32, cairo::ImageSurface);

struct ViewState {
    surface: Option<cairo::ImageSurface>,
    /// Bumped on every pixmap swap: the raster cache's surface identity,
    /// without pointer tricks (a freed-and-reallocated address could alias).
    surface_gen: u64,
    /// Rendered raster of the preview at the current view transform and
    /// generation.  Redraws that only change the crop ghosts blit this
    /// instead of re-scaling the whole image: software rasterization makes
    /// that blit proportional to the source's pixel count, which is what made
    /// stepping a crop field on a large image crawl.  A transform or pixmap
    /// change invalidates it by key mismatch.
    cache: Option<RasterCache>,
    width: u32,
    height: u32,
    mode: ZoomMode,
    scale: f64,
    offset_x: f64,
    offset_y: f64,
    pointer_x: f64,
    pointer_y: f64,
    has_pointer: bool,
    /// Pan offset captured at drag-begin; `drag-update`'s offsets are
    /// cumulative from the start point, so the live offset is base + cumulative.
    drag_base_x: f64,
    drag_base_y: f64,
    /// Crop selection mode (SPEC §3): suspends zoom/pan and draws the
    /// rubber band while the region button is depressed.
    selecting: bool,
    sel_x0: f64,
    sel_y0: f64,
    sel_x1: f64,
    sel_y1: f64,
    /// Crop insets (left, top, right, bottom) while Crop is checked; drives
    /// the semi-transparent exclusion ghosts around the preview image
    /// (SPEC §3).
    view_crop: Option<(u32, u32, u32, u32)>,
}

/// Callback invoked when a crop rubber band finishes: the crop insets, or
/// `None` for a cancelled (zero-size) band.
type BandFinalize = dyn Fn(Option<(u32, u32, u32, u32)>);

/// Hint callback for a fit-view pan attempt (SPEC §6): the UI layer turns it
/// into a toast.
type PanHint = std::boxed::Box<dyn Fn()>;

/// A zoomable/pannable image surface rendered with cairo.
#[derive(Clone)]
struct ZoomView {
    area: DrawingArea,
    state: Rc<RefCell<ViewState>>,
    /// Invoked when a rubber band finishes: the crop insets, or `None` for a
    /// cancelled (zero-size) band. `std::boxed::Box` because gtk's `Box`
    /// (widget) shadows the std one in this module.
    finalize: Rc<RefCell<Option<std::boxed::Box<BandFinalize>>>>,
    /// Invoked when the user tries to pan in fit view (SPEC §6); the UI layer
    /// turns it into a toast. Same shadowing caveat for the `Box`.
    pan_hint: Rc<RefCell<Option<PanHint>>>,
}

impl ZoomView {
    fn new() -> ZoomView {
        let area = DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);

        let state = Rc::new(RefCell::new(ViewState {
            surface: None,
            surface_gen: 0,
            cache: None,
            width: 0,
            height: 0,
            mode: ZoomMode::Fit,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            pointer_x: 0.0,
            pointer_y: 0.0,
            has_pointer: false,
            drag_base_x: 0.0,
            drag_base_y: 0.0,
            selecting: false,
            sel_x0: 0.0,
            sel_y0: 0.0,
            sel_x1: 0.0,
            sel_y1: 0.0,
            view_crop: None,
        }));
        let finalize: Rc<RefCell<Option<std::boxed::Box<BandFinalize>>>> =
            Rc::new(RefCell::new(None));

        let draw_state = state.clone();
        // Theme flag for the crop exclusion scrim's color (SPEC §3).
        let dark = adw::StyleManager::default().is_dark();
        area.set_draw_func(move |_area, cr, w, h| {
            // Cache hit when the view transform is unchanged (e.g. only the
            // crop ghosts moved): blit the cached raster instead of re-scaling
            // the whole image — on a large source that scaled blit is the
            // whole cost of the frame, and every crop step paid it.
            let hit = {
                let st = draw_state.borrow();
                let (scale, offset_x, offset_y) = current_transform(&st, w as f64, h as f64);
                st.surface.is_some()
                    && scale > 0.0
                    && st.cache.as_ref().is_some_and(|(g, s, ox, oy, cw, ch, _)| {
                        *g == st.surface_gen
                            && *s == scale
                            && *ox == offset_x
                            && *oy == offset_y
                            && *cw == w
                            && *ch == h
                    })
            };
            if !hit {
                let st = draw_state.borrow();
                let Some(surface) = st.surface.as_ref() else {
                    return;
                };
                let (image_w, image_h) = (st.width as f64, st.height as f64);
                let (scale, offset_x, offset_y) = current_transform(&st, w as f64, h as f64);
                let Ok(pixmap) = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h) else {
                    return;
                };
                let Ok(cr2) = cairo::Context::new(&pixmap) else {
                    return;
                };
                let _ = cr2.save();
                cr2.translate(offset_x, offset_y);
                cr2.scale(scale, scale);
                cr2.rectangle(0.0, 0.0, image_w, image_h);
                cr2.clip();
                let _ = cr2.set_source_surface(surface, 0.0, 0.0);
                let _ = cr2.paint();
                let _ = cr2.restore();
                let generation = st.surface_gen;
                drop(st);
                draw_state.borrow_mut().cache =
                    Some((generation, scale, offset_x, offset_y, w, h, pixmap));
            }
            let st = draw_state.borrow();
            let Some((_, _, _, _, _, _, pixmap)) = st.cache.as_ref() else {
                return;
            };
            let _ = cr.set_source_surface(pixmap, 0.0, 0.0);
            let _ = cr.paint();

            // Crop exclusion hint (SPEC §3): with Crop checked, the strips the
            // bounding box excludes draw as semi-transparent ghosts flush
            // against the preview image's edges, hinting those pixels will
            // disappear. They never cover the kept image. The rubber band's
            // dim takes over the hint while selecting.
            if !st.selecting
                && let Some((l, t, r, b)) = st.view_crop
            {
                let (scale, ox, oy) = current_transform(&st, w as f64, h as f64);
                let img_w = st.width as f64 * scale;
                let img_h = st.height as f64 * scale;
                let (tl, tt, tr, tb) = (
                    f64::from(l) * scale,
                    f64::from(t) * scale,
                    f64::from(r) * scale,
                    f64::from(b) * scale,
                );
                let scrim = if dark {
                    (0.13, 0.13, 0.13, 0.5)
                } else {
                    (0.98, 0.98, 0.99, 0.5)
                };
                cr.set_source_rgba(scrim.0, scrim.1, scrim.2, scrim.3);
                cr.rectangle(ox, oy - tt, img_w, tt);
                cr.rectangle(ox, oy + img_h, img_w, tb);
                cr.rectangle(ox - tl, oy, tl, img_h);
                cr.rectangle(ox + img_w, oy, tr, img_h);
                let _ = cr.fill();
            }

            // Crop rubber band: dim everything outside the box, outline it,
            // and label the live size in image pixels (SPEC §3).
            if st.selecting {
                let (x0, y0) = (st.sel_x0.min(st.sel_x1), st.sel_y0.min(st.sel_y1));
                let (x1, y1) = (st.sel_x0.max(st.sel_x1), st.sel_y0.max(st.sel_y1));
                if x1 - x0 > 0.5 && y1 - y0 > 0.5 {
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
                    cr.rectangle(0.0, 0.0, w as f64, y0);
                    cr.rectangle(0.0, y1, w as f64, h as f64 - y1);
                    cr.rectangle(0.0, y0, x0, y1 - y0);
                    cr.rectangle(x1, y0, w as f64 - x1, y1 - y0);
                    let _ = cr.fill();
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
                    cr.set_line_width(1.5);
                    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
                    let _ = cr.stroke();
                    let (scale, _, _) = current_transform(&st, w as f64, h as f64);
                    if scale > 0.0 {
                        let text = format!(
                            "{} × {}",
                            ((x1 - x0) / scale).round() as u32,
                            ((y1 - y0) / scale).round() as u32
                        );
                        cr.select_font_face(
                            "Sans",
                            cairo::FontSlant::Normal,
                            cairo::FontWeight::Normal,
                        );
                        cr.set_font_size(12.0);
                        if let Ok(ext) = cr.text_extents(&text) {
                            let ty = (y0 - ext.height() - 6.0).max(0.0);
                            cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
                            cr.rectangle(x0, ty, ext.width() + 8.0, ext.height() + 6.0);
                            let _ = cr.fill();
                            cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                            cr.move_to(x0 + 4.0, ty + ext.height() + 1.0);
                            let _ = cr.show_text(&text);
                        }
                    }
                }
            }
        });

        // Scrollwheel zooms about the pointer.
        let scroll = EventControllerScroll::new(EventControllerScrollFlags::BOTH_AXES);
        let scroll_state = state.clone();
        let scroll_area = area.clone();
        scroll.connect_scroll(move |_controller, _dx, dy| {
            // Crop selection suspends all zoom/pan (SPEC §3).
            if scroll_state.borrow().selecting {
                return gtk::glib::Propagation::Stop;
            }
            let factor = if dy < 0.0 { 1.2 } else { 1.0 / 1.2 };
            let (w, h) = (scroll_area.width() as f64, scroll_area.height() as f64);
            let (px, py) = {
                let st = scroll_state.borrow();
                if st.has_pointer {
                    (st.pointer_x, st.pointer_y)
                } else {
                    (w / 2.0, h / 2.0)
                }
            };
            zoom_by(&scroll_area, &scroll_state, factor, px, py);
            gtk::glib::Propagation::Stop
        });
        area.add_controller(scroll);

        // Pinch-to-zoom (touchpad / touchscreen): GTK translates touchpad
        // pinch events into a GestureZoom; scale about the pinch centroid
        // (SPEC §6). The signal carries the cumulative gesture scale, so
        // apply it as a delta from the previous emission, resetting the
        // baseline each time a pinch begins.
        let pinch = GestureZoom::new();
        let pinch_state = state.clone();
        let pinch_area = area.clone();
        let pinch_tracker = Rc::new(RefCell::new(PinchZoomTracker::new()));
        let reset_tracker = pinch_tracker.clone();
        pinch.connect_begin(move |_, _| {
            reset_tracker.borrow_mut().begin();
        });
        let apply_tracker = pinch_tracker.clone();
        pinch.connect_scale_changed(move |gesture, scale| {
            if pinch_state.borrow().selecting {
                return;
            }
            let delta = apply_tracker.borrow_mut().scale(scale);
            let (w, h) = (pinch_area.width() as f64, pinch_area.height() as f64);
            let (px, py) = match gesture.bounding_box_center() {
                Some((x, y)) => (x, y),
                None => {
                    let st = pinch_state.borrow();
                    if st.has_pointer {
                        (st.pointer_x, st.pointer_y)
                    } else {
                        (w / 2.0, h / 2.0)
                    }
                }
            };
            zoom_by(&pinch_area, &pinch_state, delta, px, py);
        });
        area.add_controller(pinch);

        // Dragging pans, but only once zoomed out of fit view; a pan attempt
        // in fit view raises a one-per-drag hint instead of silently doing
        // nothing (SPEC §6).  Pinch zoom is a separate gesture, untouched.
        let drag = GestureDrag::new();
        let begin_state = state.clone();
        let update_state = state.clone();
        let drag_area = area.clone();
        let hint_shown = Rc::new(RefCell::new(false));
        let pan_hint: Rc<RefCell<Option<PanHint>>> = Rc::new(RefCell::new(None));
        let pan_hint_update = pan_hint.clone();
        let hint_shown_begin = hint_shown.clone();
        drag.connect_drag_begin(move |_gesture, _start_x, _start_y| {
            // Remember where the pan started; drag-update offsets are
            // cumulative from this point, not per-event deltas.
            let mut st = begin_state.borrow_mut();
            st.drag_base_x = st.offset_x;
            st.drag_base_y = st.offset_y;
            drop(st);
            *hint_shown_begin.borrow_mut() = false;
        });
        drag.connect_drag_update(move |_gesture, dx, dy| {
            let mut hint_now = false;
            {
                let mut st = update_state.borrow_mut();
                if st.selecting {
                    return;
                }
                if st.mode == ZoomMode::Fit {
                    // Fit view frames the whole picture: there is nothing to
                    // pan.  Explain once per drag attempt, and only for a
                    // deliberate movement rather than hand jitter.
                    hint_now = !*hint_shown.borrow() && dx.abs() + dy.abs() > 8.0;
                    if hint_now {
                        *hint_shown.borrow_mut() = true;
                    }
                } else {
                    st.offset_x = st.drag_base_x + dx;
                    st.offset_y = st.drag_base_y + dy;
                    drag_area.queue_draw();
                }
            }
            if hint_now && let Some(hint) = pan_hint_update.borrow().as_ref() {
                hint();
            }
        });
        area.add_controller(drag);

        // Track the pointer so scroll-zoom can centre on it.
        let motion = EventControllerMotion::new();
        let motion_state = state.clone();
        motion.connect_motion(move |_motion, x, y| {
            let mut st = motion_state.borrow_mut();
            st.pointer_x = x;
            st.pointer_y = y;
            st.has_pointer = true;
        });
        area.add_controller(motion);

        // Crop rubber band (SPEC §3): while the selection mode is on,
        // click+drag draws the box; on release the insets go to the finalize
        // callback (None when the band was zero-sized, i.e. a cancelled pick).
        let band = GestureDrag::new();
        let band_state = state.clone();
        let band_area = area.clone();
        let band_finalize = finalize.clone();
        let band_state_b = band_state.clone();
        band.connect_drag_begin(move |_, x, y| {
            let mut st = band_state_b.borrow_mut();
            if !st.selecting {
                return;
            }
            st.sel_x0 = x;
            st.sel_y0 = y;
            st.sel_x1 = x;
            st.sel_y1 = y;
        });
        let band_state_u = band_state.clone();
        let band_area_u = band_area.clone();
        band.connect_drag_update(move |_, dx, dy| {
            let mut st = band_state_u.borrow_mut();
            if !st.selecting {
                return;
            }
            let w = band_area_u.width() as f64;
            let h = band_area_u.height() as f64;
            st.sel_x1 = (st.sel_x0 + dx).clamp(0.0, w);
            st.sel_y1 = (st.sel_y0 + dy).clamp(0.0, h);
            drop(st);
            band_area_u.queue_draw();
        });
        let band_state_e = band_state.clone();
        let band_area_e = band_area.clone();
        band.connect_drag_end(move |_, _dx, _dy| {
            let st = band_state_e.borrow_mut();
            if !st.selecting {
                return;
            }
            let (scale, ox, oy) =
                current_transform(&st, band_area_e.width() as f64, band_area_e.height() as f64);
            let (iw, ih) = (st.width as f64, st.height as f64);
            let (x0, y0) = (st.sel_x0.min(st.sel_x1), st.sel_y0.min(st.sel_y1));
            let (x1, y1) = (st.sel_x0.max(st.sel_x1), st.sel_y0.max(st.sel_y1));
            let band = if x1 - x0 > 0.5 && y1 - y0 > 0.5 && scale > 0.0 {
                let ix0 = ((x0 - ox) / scale).round();
                let iy0 = ((y0 - oy) / scale).round();
                let ix1 = ((x1 - ox) / scale).round();
                let iy1 = ((y1 - oy) / scale).round();
                Some((
                    ix0.clamp(0.0, iw - 1.0) as u32,
                    iy0.clamp(0.0, ih - 1.0) as u32,
                    (iw - ix1).clamp(0.0, iw - 1.0) as u32,
                    (ih - iy1).clamp(0.0, ih - 1.0) as u32,
                ))
            } else {
                None
            };
            drop(st);
            if let Some(f) = band_finalize.borrow().as_ref() {
                f(band);
            }
        });
        area.add_controller(band);

        ZoomView {
            area,
            state,
            finalize,
            pan_hint,
        }
    }

    /// Enter/leave crop selection mode (SPEC §3): crosshair cursor while on,
    /// rubber band drawn by the draw func.
    fn set_selecting(&self, on: bool) {
        let mut st = self.state.borrow_mut();
        st.selecting = on;
        st.sel_x0 = 0.0;
        st.sel_y0 = 0.0;
        st.sel_x1 = 0.0;
        st.sel_y1 = 0.0;
        drop(st);
        if let Some(cursor) = gtk::gdk::Cursor::from_name("crosshair", None) {
            self.area.set_cursor(if on { Some(&cursor) } else { None });
        }
        self.area.queue_draw();
    }

    /// Install the callback invoked when a rubber band finishes.
    fn set_finalize(&self, f: std::boxed::Box<BandFinalize>) {
        *self.finalize.borrow_mut() = Some(f);
    }

    /// Set the fit-view pan-attempt hint (SPEC §6); the UI layer turns it into
    /// a toast.
    fn set_pan_hint(&self, hint: PanHint) {
        *self.pan_hint.borrow_mut() = Some(hint);
    }

    /// Set the crop insets (left, top, right, bottom), or `None` when Crop is
    /// off; the exclusion ghosts follow (SPEC §3).
    fn set_crop_insets(&self, insets: Option<(u32, u32, u32, u32)>) {
        self.state.borrow_mut().view_crop = insets;
        self.area.queue_draw();
    }

    /// Swap in an already-converted preview pixmap (SPEC §8): the per-pixel
    /// conversion happened on a worker; `create_for_data` here is an O(1)
    /// wrapper over the bytes, so showing an image never blocks a frame
    /// callback.  `reset_view` refits the view (fresh load); false keeps the
    /// current zoom/pan, pivoting about the image's natural centre when the
    /// dimensions change (SPEC §8).
    fn set_preview(&self, data: Vec<u8>, width: u32, height: u32, reset_view: bool) {
        let Ok(surface) = cairo::ImageSurface::create_for_data(
            data,
            cairo::Format::ARgb32,
            width as i32,
            height as i32,
            (width * 4) as i32,
        ) else {
            return;
        };
        let mut st = self.state.borrow_mut();
        st.surface_gen += 1;
        st.cache = None;
        if reset_view {
            st.surface = Some(surface);
            st.width = width;
            st.height = height;
            st.mode = ZoomMode::Fit;
            st.scale = 1.0;
            st.offset_x = 0.0;
            st.offset_y = 0.0;
        } else {
            let (old_w, old_h) = (st.width, st.height);
            st.surface = Some(surface);
            st.width = width;
            st.height = height;
            if st.mode == ZoomMode::Manual && old_w != 0 && old_h != 0 {
                // Pivot about the image's natural centre: keep its centre fixed
                // in screen space so a size change doesn't drift the view
                // (SPEC §8). The zoom scale itself is untouched.
                st.offset_x += st.scale * (old_w as f64 - width as f64) / 2.0;
                st.offset_y += st.scale * (old_h as f64 - height as f64) / 2.0;
            }
        }
        self.area.queue_draw();
    }

    fn set_fit(&self) {
        self.state.borrow_mut().mode = ZoomMode::Fit;
        self.area.queue_draw();
    }

    fn set_actual_size(&self) {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        let mut st = self.state.borrow_mut();
        st.scale = 1.0;
        st.offset_x = (w - st.width as f64) / 2.0;
        st.offset_y = (h - st.height as f64) / 2.0;
        st.mode = ZoomMode::Manual;
        self.area.queue_draw();
    }

    fn zoom_in(&self) {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        zoom_by(&self.area, &self.state, 1.25, w / 2.0, h / 2.0);
    }

    fn zoom_out(&self) {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        zoom_by(&self.area, &self.state, 0.8, w / 2.0, h / 2.0);
    }
}

/// The bottom-overlay progress indicator (SPEC §8): a rounded track the
/// app draws itself — dark and near-opaque so it reads on any backdrop and
/// theme — with the pulse/fill drawn on it and the run's label a centred
/// `GtkOverlay` child in white bold.  The track fills the widget's whole
/// allocation and the label is centred in the same rectangle, so the text
/// always sits **inside** the bar; `set_label` grows the bar around the
/// label's own measurement (≈1.5 em tall for one line).  The pulse is a
/// block bouncing side to side, driven by the 30 ms tick; `set_fraction`
/// switches to a determinate fill while saving.
#[derive(Clone)]
struct PulseBar {
    area: DrawingArea,
    label: Label,
    /// `Some(f)`: determinate fill of `f`; `None`: pulse mode.
    fraction: Rc<RefCell<Option<f64>>>,
    phase: Rc<RefCell<f64>>,
    /// Bar + centred label: what the bottom overlay shows.
    wrap: gtk::Overlay,
}

/// White bold markup for the bar's label (SPEC §8): the track is dark in
/// every theme, so the text cannot rely on the theme's foreground color.
/// Label texts are internal constants (SPEC §8) with no markup characters.
fn bar_markup(text: &str) -> String {
    format!("<span foreground=\"#ffffff\" weight=\"600\">{text}</span>")
}

/// A rounded-end bar segment starting at `x`, spanning `width` by `h`:
/// used for the track and the moving block alike.
fn rounded_bar(cr: &cairo::Context, x: f64, width: f64, h: f64) {
    let r = (h / 2.0).min(width / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(
        x + r,
        h / 2.0,
        r,
        std::f64::consts::PI / 2.0,
        1.5 * std::f64::consts::PI,
    );
    cr.arc(
        x + width - r,
        h / 2.0,
        r,
        1.5 * std::f64::consts::PI,
        0.5 * std::f64::consts::PI,
    );
    cr.close_path();
}

impl PulseBar {
    fn new() -> PulseBar {
        let label = Label::new(None);
        label.set_halign(Align::Center);
        label.set_valign(Align::Center);
        label.set_can_target(false);
        // Breathing room so the text never touches the bar's ends.
        label.set_margin_start(12);
        label.set_margin_end(12);
        let area = DrawingArea::new();
        let fraction = Rc::new(RefCell::new(None::<f64>));
        let phase = Rc::new(RefCell::new(0.0));
        let draw_fraction = fraction.clone();
        let draw_phase = phase.clone();
        area.set_draw_func(move |_area, cr, w, h| {
            let (w, h) = (w as f64, h as f64);
            // Dark, near-opaque track.
            rounded_bar(cr, 0.0, w, h);
            cr.set_source_rgba(0.13, 0.13, 0.15, 0.85);
            let _ = cr.fill();
            // The moving part, Adwaita's accent blue: a determinate fill,
            // or a block bouncing side to side (a 0→1→0 triangle wave).
            cr.set_source_rgba(0.208, 0.518, 0.894, 1.0);
            match *draw_fraction.borrow() {
                Some(f) => {
                    rounded_bar(cr, 0.0, (w * f.clamp(0.0, 1.0)).max(h), h);
                }
                None => {
                    let t = {
                        let p = *draw_phase.borrow();
                        if p < 1.0 { p } else { 2.0 - p }
                    };
                    let block = (w * 0.28).max(h).min(w);
                    rounded_bar(cr, t * (w - block), block, h);
                }
            }
            let _ = cr.fill();
            // No backdrop pill under the label: the track's own dark,
            // near-opaque fill (and the accent block passing under the
            // white bold text) is the contrast mechanism (SPEC §8).
        });
        let wrap = gtk::Overlay::new();
        wrap.set_can_target(false);
        wrap.set_child(Some(&area));
        wrap.add_overlay(&label);
        PulseBar {
            area,
            label,
            fraction,
            phase,
            wrap,
        }
    }

    /// Advance one pulse frame from the 30 ms pipeline tick: each call
    /// moves the bouncing block along the track (SPEC §8).
    fn pulse(&self) {
        let mut p = self.phase.borrow_mut();
        *p = (*p + 0.08).rem_euclid(2.0);
        drop(p);
        self.area.queue_draw();
    }

    /// Switch to determinate fill mode (save progress).
    fn set_fraction(&self, f: f64) {
        *self.fraction.borrow_mut() = Some(f.clamp(0.0, 1.0));
        self.area.queue_draw();
    }

    /// Switch back to pulse mode (a pipeline or the load is running).
    fn set_pulse_mode(&self) {
        *self.fraction.borrow_mut() = None;
        self.area.queue_draw();
    }

    /// Name the run inside the bar (SPEC §8), and grow the bar around it:
    /// a GtkOverlay does not size to its overlay children, so the label's
    /// own measurement drives the track's size request.
    fn set_label(&self, text: &str) {
        self.label.set_markup(&bar_markup(text));
        let (w, _, _, _) = self.label.measure(gtk::Orientation::Horizontal, -1);
        let (_, h, _, _) = self.label.measure(gtk::Orientation::Vertical, -1);
        self.area
            .set_size_request((w + 24).max(240), h.saturating_add(4).max(16));
    }
}

fn current_transform(st: &ViewState, w: f64, h: f64) -> (f64, f64, f64) {
    if st.mode == ZoomMode::Fit {
        // The preview is the pipeline result, so with Crop checked fit frames
        // the cropped area automatically (SPEC §3/§6).
        if st.width == 0 || st.height == 0 {
            return (1.0, 0.0, 0.0);
        }
        let scale = (w / st.width as f64)
            .min(h / st.height as f64)
            .max(f64::MIN_POSITIVE);
        (
            scale,
            (w - st.width as f64 * scale) / 2.0,
            (h - st.height as f64 * scale) / 2.0,
        )
    } else {
        (st.scale, st.offset_x, st.offset_y)
    }
}

fn zoom_by(area: &DrawingArea, state: &Rc<RefCell<ViewState>>, factor: f64, px: f64, py: f64) {
    let (w, h) = (area.width() as f64, area.height() as f64);
    let mut st = state.borrow_mut();
    let (current_scale, current_ox, current_oy) = current_transform(&st, w, h);
    if current_scale <= 0.0 {
        return;
    }
    let new_scale = (current_scale * factor).clamp(0.02, 32.0);
    let ratio = new_scale / current_scale;
    st.offset_x = px - (px - current_ox) * ratio;
    st.offset_y = py - (py - current_oy) * ratio;
    st.scale = new_scale;
    st.mode = ZoomMode::Manual;
    area.queue_draw();
}

fn file_display_name(file: &File) -> String {
    file.basename()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "Image".to_string())
}

/// A snapshot of the checked operations, taken on the UI thread so the worker
/// never touches GTK widgets.
#[derive(Clone)]
struct PipelinePlan {
    source_uri: String,
    crop: bool,
    crop_left: u32,
    crop_top: u32,
    crop_right: u32,
    crop_bottom: u32,
    resize: bool,
    width: u32,
    height: u32,
    convert: bool,
    target_format: ImageFormat,
    quality: u32,
    degrees: u32,
    flip_h: bool,
    flip_v: bool,
    source_format: ImageFormat,
    generation: u64,
}

/// The pipeline's in-RAM result, kept until the user commits a save (SPEC §8).
/// Nothing is written to disk until then.
#[derive(Clone)]
struct PipelineResult {
    /// Which run produced this; a poll only accepts its own run's result.
    generation: u64,
    /// Post-operation, pre-encode pixels **in the source's color space**;
    /// used to re-encode if the save format differs from the format the
    /// preview was encoded in.
    pixels: DynamicImage,
    /// Encoded bytes for `format` — the color profile is re-embedded at
    /// commit time (SPEC §4), so these bytes are the save's minus that step.
    encoded: Vec<u8>,
    format: ImageFormat,
    /// **Display-referred** preview pixels (SPEC §8): for a profiled source
    /// always `Some` — the file-space pixels converted to sRGB for the cairo
    /// surface; `None` for sRGB sources, whose pixels are already
    /// display-correct and are reused by reference instead of copying the
    /// whole image a second time.
    preview: Option<DynamicImage>,
    dimensions: (u32, u32),
    /// The source's detected color space (SPEC §2/§4): the commit path
    /// re-embeds its profile into whatever bytes get written.
    color_space: ImageColorSpace,
    /// Predicted file size of the save (SPEC §7), computed on the worker;
    /// `None` only if the proxy encode failed.
    estimated_size: Option<u64>,
    /// The preview pixmap converted on the worker (SPEC §8): the poll swaps
    /// it in on the UI thread without touching a single pixel there.  `None`
    /// only if the conversion failed (OOM).
    preview_data: Option<(Vec<u8>, u32, u32)>,
}

/// Runs the preview pipeline off-thread with cooperative cancellation.
#[derive(Clone)]
struct PipelineRunner {
    /// Latest finished result (in RAM), or None.  Arc-wrapped: the 30 ms poll
    /// and the commit path take a shared reference to the result instead of
    /// deep-copying megabytes of pixels out of it.
    result: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<PipelineResult>>>>,
    /// Latest failure as (generation, message), or None.
    error: std::sync::Arc<std::sync::Mutex<Option<(u64, String)>>>,
    /// Set to true to abort the in-flight worker between stages.
    cancel: std::sync::Arc<std::sync::Mutex<std::sync::Arc<AtomicBool>>>,
    /// Bumped per run so stale results/polls are discarded.
    generation: std::sync::Arc<AtomicU64>,
    /// True while a worker is still winding down after a cancel (its stage in
    /// progress runs to completion).  The schedule gate refuses to start a
    /// new run while this is set: one worker at a time (SPEC §8).
    worker_busy: std::sync::Arc<AtomicBool>,
    /// The operation the worker is running *right now* (SPEC §8): the 30 ms
    /// poll reads it and puts it on the busy bar, so the label follows the
    /// pipeline stage by stage.
    stage: std::sync::Arc<std::sync::Mutex<String>>,
}

impl PipelineRunner {
    fn new() -> PipelineRunner {
        PipelineRunner {
            result: std::sync::Arc::new(std::sync::Mutex::new(None)),
            error: std::sync::Arc::new(std::sync::Mutex::new(None)),
            cancel: std::sync::Arc::new(std::sync::Mutex::new(std::sync::Arc::new(
                AtomicBool::new(false),
            ))),
            stage: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
            generation: std::sync::Arc::new(AtomicU64::new(0)),
            worker_busy: std::sync::Arc::new(AtomicBool::new(false)),
        }
    }
}

/// The heavy preview work, off-thread: apply the checked operations to the
/// in-RAM source → convert (encode + decode back for real artifacts) when
/// checked.  Cooperative cancellation via `cancel`; everything stays in RAM.
///
/// `cached` is the session's decoded source (SPEC §8): the pipeline copies
/// from it instead of re-reading and re-decoding the file on every control
/// change.  The fallback read only happens if the cache is somehow empty.
/// Busy-bar label for one pipeline stage (SPEC §8): the operation running
/// right now, with an ellipsis.
fn stage_label(op: &str) -> String {
    format!("{op}…")
}

fn perform_pipeline(
    plan: &PipelinePlan,
    cancel: &AtomicBool,
    cached: Option<&std::sync::Arc<LoadedSource>>,
    stage: &std::sync::Mutex<String>,
) -> Result<PipelineResult, String> {
    let stopped = || cancel.load(Ordering::Relaxed);
    if stopped() {
        return Err("cancelled".to_string());
    }
    // The color space is detected once at open (SPEC §2) and travels with
    // the cached source; the fallback read re-detects from the same bytes.
    let (mut image, color_space) = match cached {
        Some(src) => (src.image.clone(), src.color_space.clone()),
        None => {
            let source = gio::File::for_uri(&plan.source_uri);
            let source = load_image_file(&source).map_err(|e| e.to_string())?;
            (source.image, source.color_space)
        }
    };
    if stopped() {
        return Err("cancelled".to_string());
    }
    // Crop runs before every other operation (SPEC §3): the resize spinners
    // and the whole preview operate on the cropped region.
    if plan.crop {
        *stage.lock().unwrap() = stage_label("Crop");
        image = crop_image(
            &image,
            plan.crop_left,
            plan.crop_top,
            plan.crop_right,
            plan.crop_bottom,
        )
        .map_err(|e| e.to_string())?;
    }
    if stopped() {
        return Err("cancelled".to_string());
    }
    if plan.resize {
        *stage.lock().unwrap() = stage_label("Resize");
        image = resize_image_managed(&image, plan.width, plan.height, &color_space, &stopped)
            .map_err(|e| e.to_string())?;
    }
    if stopped() {
        return Err("cancelled".to_string());
    }
    if plan.degrees != 0 {
        *stage.lock().unwrap() = stage_label("Rotate");
        image = rotate_image(&image, plan.degrees).map_err(|e| e.to_string())?;
    }
    if stopped() {
        return Err("cancelled".to_string());
    }
    if plan.flip_h || plan.flip_v {
        *stage.lock().unwrap() = stage_label("Flip");
        image = flip_image(&image, plan.flip_h, plan.flip_v).map_err(|e| e.to_string())?;
    }
    if stopped() {
        return Err("cancelled".to_string());
    }
    // Estimated file size for the tile (SPEC §7): proxy-encode the post-op
    // pixels at the effective settings — on this worker, never the UI thread.
    let out_format = if plan.convert {
        plan.target_format
    } else {
        plan.source_format
    };
    let out_quality = if out_format == ImageFormat::Jpeg {
        plan.quality
    } else {
        0
    };
    let estimated_size = estimate_encoded_size(&image, out_format, out_quality);
    if stopped() {
        return Err("cancelled".to_string());
    }
    // When Convert is checked we re-encode and decode back so the preview shows
    // real artifacts; otherwise the preview reuses the post-op pixels by
    // reference (no second full-image copy).
    let (preview, encoded, format) = if plan.convert {
        *stage.lock().unwrap() = stage_label("Convert");
        let encoded = encode_image(&image, plan.target_format, plan.quality as u8)
            .map_err(|e| e.to_string())?;
        if stopped() {
            return Err("cancelled".to_string());
        }
        let preview = load_image_from_bytes(&encoded)
            .map_err(|e| e.to_string())?
            .0;
        (Some(preview), encoded, plan.target_format)
    } else {
        (None, Vec::new(), plan.source_format)
    };

    // The preview build is the long tail on large sources (display-referred
    // transform + pixel conversion): name it on the bar and check the cancel
    // flag between its substeps, so a superseded worker winds down within one
    // substep instead of one monolithic block (SPEC §8).
    *stage.lock().unwrap() = stage_label("Preparing preview");
    if stopped() {
        return Err("cancelled".to_string());
    }
    // Display-referred preview (SPEC §8): the cairo surface shows sRGB, so a
    // profiled source's preview pixels are converted from the file's color
    // space before upload. sRGB sources keep the byte-identical path — the
    // preview stays `None` and the poll reuses `pixels` by reference.
    let preview = if color_space.is_srgb() {
        preview
    } else {
        let converted = color_space
            .display_referred(preview.as_ref().unwrap_or(&image))
            .expect("profiled color space always has a display transform");
        if stopped() {
            return Err("cancelled".to_string());
        }
        Some(converted)
    };

    // The preview pixmap is converted here, on the worker (SPEC §8): the UI
    // thread later swaps the bytes in without per-pixel work of its own.
    let preview_data = preview_surface_data(preview.as_ref().unwrap_or(&image), &stopped);
    if preview_data.is_none() && stopped() {
        return Err("cancelled".to_string());
    }
    let dimensions = image.dimensions();
    Ok(PipelineResult {
        generation: plan.generation,
        pixels: image,
        encoded,
        format,
        preview,
        dimensions,
        color_space,
        estimated_size,
        preview_data,
    })
}

/// Shared "something heavy is running" state: shows a bottom overlay pulsating
/// bar and disables the action buttons + image interactions.
#[derive(Clone)]
struct BusyState {
    apply: Button,
    save_as: Button,
    /// True only while a commit (save) is in flight: the sole reason exit may
    /// be deferred (SPEC §4/§8).  A preview pipeline never defers it.
    committing: Rc<RefCell<bool>>,
    /// Widgets disabled while a pipeline/commit runs (zoom controls + image).
    interactions: Vec<gtk::Widget>,
    overlay_box: gtk::Box,
    bar: PulseBar,
    active: Rc<RefCell<bool>>,
}

impl BusyState {
    fn start(&self) {
        *self.active.borrow_mut() = true;
        for w in &self.interactions {
            w.set_sensitive(false);
        }
        self.apply.set_sensitive(false);
        self.save_as.set_sensitive(false);
        self.overlay_box.set_visible(true);
    }

    fn finish(&self) {
        *self.active.borrow_mut() = false;
        for w in &self.interactions {
            w.set_sensitive(true);
        }
        self.overlay_box.set_visible(false);
    }

    fn pulse(&self) {
        self.bar.pulse();
    }
}

unsafe extern "C" {
    fn setpriority(which: i32, who: i32, prio: i32) -> i32;
}

const PRIO_PROCESS: i32 = 0;

/// Convert pixels to the ARGB32 bytes the preview surface wraps (SPEC §8).
/// Pure per-pixel CPU work over the whole image: always runs on a worker
/// (load or pipeline), never in a frame callback on the UI thread.  The
/// surface itself is created on the UI thread from these bytes — an O(1)
/// wrapper, since `cairo::ImageSurface` is not `Send`.
fn preview_surface_data(
    image: &DynamicImage,
    stopped: &dyn Fn() -> bool,
) -> Option<(Vec<u8>, u32, u32)> {
    if stopped() {
        return None;
    }
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let argb = rgba_to_cairo_argb32_managed(rgba.into_raw().as_slice(), stopped)?;
    if stopped() {
        return None;
    }
    Some((argb, width, height))
}

/// Timestamped pipeline-scheduling log for the e2e oracles (the coalescing
/// window's lower bound is measured from these lines, not from sleeps),
/// gated behind TRIMPHOTO_TIMING so ordinary runs stay silent.
fn timing_log(event: &str) {
    if std::env::var_os("TRIMPHOTO_TIMING").is_none() {
        return;
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    eprintln!("TRIMPHOTO-TIMING {event} {ms}");
}

/// Owns the preview pipeline lifecycle, the gating of Apply/Save as, and the
/// commit (write) of the in-RAM pipeline result.
#[derive(Clone)]
struct Controller {
    context: ApplyContext,
    runner: PipelineRunner,
    busy: BusyState,
    toast_overlay: ToastOverlay,
    source_format: Rc<RefCell<ImageFormat>>,
    source_jpeg_quality: Rc<RefCell<u32>>,
    /// The decoded source, kept in RAM for the whole session so the preview
    /// pipeline never re-reads and re-decodes the file (SPEC §8).  Dropped
    /// after a save writes a new file state.
    source_cache: Rc<RefCell<Option<std::sync::Arc<LoadedSource>>>>,
    /// Debounce generation for the 550 ms coalescing window.
    schedule_gen: Rc<RefCell<u64>>,
    /// When the last control change landed: the gate starts a pipeline only
    /// once at least 550 ms have passed since this instant (SPEC §8).
    last_change: Rc<RefCell<std::time::Instant>>,
    /// True from a control change until the resulting pipeline has landed, so
    /// Apply/Save as can never commit a stale in-RAM result.
    pending_job: Rc<RefCell<bool>>,
    /// True while populate seeds the controls, so seeding doesn't schedule a
    /// spurious preview pipeline (and its pulsating overlay).
    seeding: Rc<RefCell<bool>>,
    error_bar: gtk::Box,
    error_label: Label,
    /// True while the latest pipeline failed; keeps Save/Save as disabled
    /// until a run succeeds (SPEC §4).
    error_active: Rc<RefCell<bool>>,
    window: ApplicationWindow,
    save_action: gio::SimpleAction,
    saveas_action: gio::SimpleAction,
}

impl Controller {
    fn build_plan(&self) -> Result<PipelinePlan, String> {
        let c = &self.context;
        let source = c.current_file.borrow().clone();
        let target = if c.format_row.selected() == 0 {
            ImageFormat::Jpeg
        } else {
            ImageFormat::Png
        };
        // PNG effort is fixed at the maximum (SPEC §7); the slider is JPEG's.
        let quality = clamp_dimension(c.jpeg_scale.value());
        let (crop_left, crop_top, crop_right, crop_bottom) = self.crop_insets_clamped();
        let (crop, resize, _rotate, _flip, convert) = self.active_operations();
        Ok(PipelinePlan {
            source_uri: source.uri().to_string(),
            crop,
            crop_left,
            crop_top,
            crop_right,
            crop_bottom,
            resize,
            width: clamp_dimension(c.width_row.value()),
            height: clamp_dimension(c.height_row.value()),
            convert,
            target_format: target,
            quality,
            degrees: *c.rotation.borrow(),
            flip_h: *c.flip_h.borrow(),
            flip_v: *c.flip_v.borrow(),
            source_format: image_format_for_file(&source, ImageFormat::Png),
            generation: 0,
        })
    }

    /// Cancel any in-flight pipeline and (re)start one after 550 ms so a
    /// slider drag doesn't spawn a pipeline per event.
    fn schedule(&self) {
        timing_log("schedule");
        *self.pending_job.borrow_mut() = true;
        *self.last_change.borrow_mut() = std::time::Instant::now();
        self.runner
            .cancel
            .lock()
            .unwrap()
            .store(true, Ordering::Relaxed);
        // Bump the debounce generation; only the newest gate may start a
        // pipeline, so a burst of control changes coalesces into one restart.
        let g = {
            let mut g = self.schedule_gen.borrow_mut();
            *g += 1;
            *g
        };
        // The gate checks both promises every 30 ms: at least 550 ms since the
        // last control change, and no worker winding down (cancellation takes
        // effect at a stage boundary, so a stage in progress runs to
        // completion — SPEC §8).  Until both hold the pipeline simply does not
        // start; a burst of clicks never stacks workers on a dying one.
        let me = self.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
            if *me.schedule_gen.borrow() != g {
                return gtk::glib::ControlFlow::Break;
            }
            if me.last_change.borrow().elapsed() < std::time::Duration::from_millis(550) {
                return gtk::glib::ControlFlow::Continue;
            }
            if me.runner.worker_busy.load(Ordering::Relaxed) {
                return gtk::glib::ControlFlow::Continue;
            }
            me.start_pipeline();
            gtk::glib::ControlFlow::Break
        });
    }

    fn start_pipeline(&self) {
        timing_log("start");
        let mut plan = match self.build_plan() {
            Ok(p) => p,
            Err(e) => {
                *self.error_active.borrow_mut() = true;
                self.show_error(&format!("Could not preview: {e}"));
                self.update_gating();
                return;
            }
        };
        let gen_id = self.runner.generation.fetch_add(1, Ordering::Relaxed) + 1;
        plan.generation = gen_id;

        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        *self.runner.cancel.lock().unwrap() = cancel.clone();
        let result_slot = self.runner.result.clone();
        let error_slot = self.runner.error.clone();
        // The decoded source lives in RAM for the session (SPEC §8): hand the
        // worker a shared reference, never a fresh read + decode.
        let cached = self.source_cache.borrow().clone();
        // Seed the bar with the first operation this run will perform (SPEC
        // §8); the worker advances it stage by stage while it runs.
        let seed = if plan.crop {
            stage_label("Crop")
        } else if plan.resize {
            stage_label("Resize")
        } else if plan.degrees != 0 {
            stage_label("Rotate")
        } else if plan.flip_h || plan.flip_v {
            stage_label("Flip")
        } else if plan.convert {
            stage_label("Convert")
        } else {
            "Working…".to_string()
        };
        *self.runner.stage.lock().unwrap() = seed.clone();
        let stage_w = self.runner.stage.clone();
        self.runner.worker_busy.store(true, Ordering::Relaxed);
        let busy = self.runner.worker_busy.clone();
        std::thread::spawn(move || {
            // A drop guard resets the flag even if the pipeline panics, so a
            // dead worker can never wedge the schedule gate forever.
            struct Reset(std::sync::Arc<AtomicBool>);
            impl Drop for Reset {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Relaxed);
                }
            }
            let _reset = Reset(busy);
            // Reduced scheduling priority (who = 0: this thread): an in-flight
            // stage must never starve the UI thread (SPEC §8).
            let _ = unsafe { setpriority(PRIO_PROCESS, 0, 10) };
            match perform_pipeline(&plan, &cancel, cached.as_ref(), &stage_w) {
                Ok(res) => {
                    *result_slot.lock().unwrap() = Some(std::sync::Arc::new(res));
                }
                Err(e) => {
                    // Cancellation is not a user-facing error; only a real
                    // failure is recorded so the poll can surface it.
                    if !cancel.load(Ordering::Relaxed) {
                        *error_slot.lock().unwrap() = Some((plan.generation, e));
                    }
                }
            }
        });

        self.busy.bar.set_pulse_mode();
        self.busy.bar.set_label(&seed);
        self.busy.start();
        let mut shown = String::new();
        let me = self.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
            // Superseded by a newer run? Stop; the newer poll owns the UI.
            if me.runner.generation.load(Ordering::Relaxed) != gen_id {
                return gtk::glib::ControlFlow::Break;
            }
            me.busy.pulse();
            // Follow the worker's stage: the bar names the operation running
            // *right now* (SPEC §8).  A superseded run names the handoff
            // instead — its stage is about to be discarded and the newest run
            // has not been dispatched yet, so pulsating its stage would
            // misdescribe what is running.
            let superseded = me.runner.cancel.lock().unwrap().load(Ordering::Relaxed);
            let cur = if superseded {
                stage_label("Restarting")
            } else {
                me.runner.stage.lock().unwrap().clone()
            };
            if cur != shown {
                shown = cur;
                me.busy.bar.set_label(&shown);
            }
            // Superseded mid-flight (SPEC §8): a newer control change set the
            // cancel flag.  This run may still land a result — the worker can
            // finish before it observes the flag — but a cancelled run's pixels
            // are stale: accept nothing, keep the bar pulsing until the newest
            // run takes over, and leave Apply / Save as disabled until a run
            // succeeds with the current controls.
            if superseded {
                return gtk::glib::ControlFlow::Continue;
            }
            let res = me.runner.result.lock().unwrap().clone();
            if let Some(res) = res {
                // Ignore a stale result left in RAM by an earlier run; only
                // this run's result may update the preview.
                if res.generation != gen_id {
                    return gtk::glib::ControlFlow::Continue;
                }
                // Keep the result in RAM for a later commit; only display it.
                *me.pending_job.borrow_mut() = false;
                *me.error_active.borrow_mut() = false;
                me.hide_error();
                // SPEC §8: the bytes were converted on the worker; swapping
                // them in is an O(1) surface wrap.  The fallback conversion
                // runs only if the worker's conversion failed (OOM).
                let (data, w, h) = match res.preview_data.clone() {
                    Some((data, w, h)) => (data, w, h),
                    None => {
                        match preview_surface_data(
                            res.preview.as_ref().unwrap_or(&res.pixels),
                            &|| false,
                        ) {
                            Some((data, w, h)) => (data, w, h),
                            None => return gtk::glib::ControlFlow::Break,
                        }
                    }
                };
                me.context.preview.set_preview(data, w, h, false);
                // Estimated-size tile (SPEC §7).
                let est = res
                    .estimated_size
                    .map(humanize_bytes)
                    .unwrap_or_else(|| "—".to_string());
                me.context.convert_size_row.set_subtitle(&est);
                me.busy.finish();
                me.update_gating();
                return gtk::glib::ControlFlow::Break;
            }
            // A real failure for this run: surface it, keep Save disabled and
            // drop any stale result so nothing can be committed (SPEC §4).
            let err = me.runner.error.lock().unwrap().clone();
            if let Some((eg, msg)) = err {
                if eg != gen_id {
                    return gtk::glib::ControlFlow::Continue;
                }
                *me.runner.error.lock().unwrap() = None;
                *me.pending_job.borrow_mut() = false;
                *me.error_active.borrow_mut() = true;
                *me.runner.result.lock().unwrap() = None;
                me.show_error(&msg);
                me.busy.finish();
                me.update_gating();
                return gtk::glib::ControlFlow::Break;
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    /// Surface an error in the dismissable banner (SPEC §4).
    fn show_error(&self, msg: &str) {
        self.error_label.set_text(msg);
        self.error_bar.set_visible(true);
    }

    fn hide_error(&self) {
        self.error_bar.set_visible(false);
    }

    /// Apply/Save as are sensitive only if ≥1 op is checked AND the pipeline
    /// would actually change the image (SPEC §4).
    /// Convert is active iff the target format differs from the source's, or
    /// the JPEG quality differs from the source's own (SPEC §3/§7).
    fn convert_active(&self) -> bool {
        let target = if self.context.format_row.selected() == 0 {
            ImageFormat::Jpeg
        } else {
            ImageFormat::Png
        };
        let source = *self.source_format.borrow();
        if target != source {
            return true;
        }
        target == ImageFormat::Jpeg
            && clamp_dimension(self.context.jpeg_scale.value())
                != *self.source_jpeg_quality.borrow()
    }

    /// Which operations are doing something right now: an operation is active
    /// exactly when its controls differ from the defaults they were seeded
    /// with, so "nothing changed" == "the pipeline skips it" (SPEC §3/§4).
    fn active_operations(&self) -> (bool, bool, bool, bool, bool) {
        let crop = self.context.crop_left_row.value() > 0.0
            || self.context.crop_top_row.value() > 0.0
            || self.context.crop_right_row.value() > 0.0
            || self.context.crop_bottom_row.value() > 0.0;
        let (sw, sh) = self.effective_dimensions();
        let resize = clamp_dimension(self.context.width_row.value()) != sw
            || clamp_dimension(self.context.height_row.value()) != sh;
        let rotate = *self.context.rotation.borrow() != 0;
        let flip = *self.context.flip_h.borrow() || *self.context.flip_v.borrow();
        let convert = self.convert_active();
        (crop, resize, rotate, flip, convert)
    }

    fn update_gating(&self) {
        let running = *self.busy.active.borrow();

        // An operation is active exactly when its controls differ from the
        // defaults they are seeded with (SPEC §3); Save enables iff at least
        // one is (SPEC §4).
        let (crop, resize, rotate, flip, convert) = self.active_operations();
        let on = !running
            && !*self.pending_job.borrow()
            && !*self.error_active.borrow()
            && (crop || resize || rotate || flip || convert);
        // The GActions are the source of truth (they also drive Ctrl+S /
        // Ctrl+Shift+S); the buttons mirror their enabled state.
        self.save_action.set_enabled(on);
        self.saveas_action.set_enabled(on);
        self.busy.apply.set_sensitive(on);
        self.busy.save_as.set_sensitive(on);
    }

    fn quality_for(&self, fmt: ImageFormat) -> u32 {
        match fmt {
            ImageFormat::Jpeg => clamp_dimension(self.context.jpeg_scale.value()),
            ImageFormat::Png => 90, // effort fixed at max (SPEC §7)
            _ => 90,
        }
    }

    /// Ask before overwriting an existing file (SPEC §4). GTK4 dialogs are
    /// non-blocking, so this shows an `adw::AlertDialog` and calls
    /// `on_result(true)` only if the user confirms; the write then proceeds
    /// from that callback.
    fn confirm_overwrite_async<F>(&self, dest: &File, on_result: F)
    where
        F: FnOnce(bool) + 'static,
    {
        let name = dest
            .basename()
            .map(|b| b.to_string_lossy().to_string())
            .unwrap_or_default();
        let body = format!(
            "Will be saved as <i>{}</i>",
            gtk::glib::markup_escape_text(&name)
        );
        let dialog = adw::AlertDialog::builder()
            .heading("Overwrite existing file?")
            .body(&body)
            .body_use_markup(true)
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("overwrite", "Overwrite")]);
        dialog.set_default_response(Some("cancel"));
        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |response| {
                on_result(response.as_str() == "overwrite");
            },
        );
    }

    /// Refresh the Convert "Saves as" tile: show the sibling file name when
    /// the selected target format differs from the source's and Convert is
    /// checked (SPEC §3); hide it otherwise.
    fn refresh_convert_name(&self) {
        let source_format = *self.source_format.borrow();
        let target = if self.context.format_row.selected() == 0 {
            ImageFormat::Jpeg
        } else {
            ImageFormat::Png
        };
        let show = target != source_format;
        self.context.convert_name_row.set_visible(show);
        if show {
            let current = self.context.current_file.borrow();
            let sibling = sibling_for_format(&current, target);
            let name = sibling
                .basename()
                .map(|b| b.to_string_lossy().to_string())
                .unwrap_or_default();
            self.context.convert_name_row.set_subtitle(&name);
        }
    }

    /// Clamped crop insets when Crop is checked, else zeros (SPEC §3).
    fn crop_insets_clamped(&self) -> (u32, u32, u32, u32) {
        let (w, h) = *self.context.dimensions.borrow();
        clamped_crop_insets(
            self.context.crop_left_row.value(),
            self.context.crop_top_row.value(),
            self.context.crop_right_row.value(),
            self.context.crop_bottom_row.value(),
            w,
            h,
        )
    }

    /// The dimensions the resize operation actually works on: the source
    /// minus the crop insets while Crop is checked (SPEC §3/§4).
    fn effective_dimensions(&self) -> (u32, u32) {
        let (w, h) = *self.context.dimensions.borrow();
        let (l, t, r, b) = self.crop_insets_clamped();
        (w - l - r, h - t - b)
    }

    /// Push the current crop state into the preview — exclusion ghosts — and
    /// refresh the "Cropped size" tile (SPEC §3). The resize base follows the
    /// crop: the baseline (presets, aspect link) becomes the effective
    /// dimensions and the resize spinners reset to it, so no stale target
    /// can linger from before the crop changed.
    fn update_crop_view(&self) {
        let (w, h) = *self.context.dimensions.borrow();
        let (l, t, r, b) = self.crop_insets_clamped();
        self.context.preview.set_crop_insets(Some((l, t, r, b)));
        let eff = (w - l - r, h - t - b);
        self.context.crop_size_row.set_subtitle(&subtitle_for(eff));
        *self.context.baseline.borrow_mut() = eff;
        *self.seeding.borrow_mut() = true;
        self.context.width_row.set_value(f64::from(eff.0));
        self.context.height_row.set_value(f64::from(eff.1));
        *self.seeding.borrow_mut() = false;
    }

    /// Open the Save-as chooser (also triggered by Ctrl+Shift+S).
    fn open_save_as(&self, window: &ApplicationWindow) {
        let c = self.clone();
        let suggested = {
            let current = c.context.current_file.borrow();
            let base = current.basename().unwrap_or_else(|| PathBuf::from("image"));
            let stem = base
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "image".to_string());
            let extension = if c.convert_active() {
                if c.context.format_row.selected() == 0 {
                    "jpg".to_string()
                } else {
                    "png".to_string()
                }
            } else {
                base.extension()
                    .map(|e| e.to_string_lossy().to_string())
                    .unwrap_or_else(|| "png".to_string())
            };
            format!("{stem}.{extension}")
        };

        let dialog = gtk::FileDialog::new();
        dialog.set_title("Save as");
        dialog.set_initial_name(Some(&suggested));
        if let Some(parent) = c.context.current_file.borrow().parent() {
            dialog.set_property("initial-folder", &parent);
        }

        dialog.save(
            Some(window),
            None::<&gtk::gio::Cancellable>,
            move |result| match result {
                Ok(file) => c.commit(Some(&file)),
                Err(error) => c
                    .toast_overlay
                    .add_toast(Toast::new(&format!("Save not completed: {error}"))),
            },
        );
    }

    /// Write the previewed (in-RAM) result to disk. Encode here only if the
    /// chosen format differs from the format the preview was encoded in.
    fn commit(&self, destination: Option<&File>) {
        let result = match self.runner.result.lock().unwrap().clone() {
            Some(r) => r,
            None => {
                self.toast_overlay
                    .add_toast(Toast::new("Nothing to save yet"));
                return;
            }
        };
        let source_file = self.context.current_file.borrow().clone();
        let eff = result.format;

        // (destination, the format its bytes will be encoded in).  The encode
        // itself runs on the commit worker (SPEC §8): a large image must never
        // freeze the window mid-commit.
        let (dest, out_fmt): (File, ImageFormat) = if let Some(dest) = destination {
            let fmt = image_format_for_file(dest, eff);
            (dest.clone(), fmt)
        } else if eff != *self.source_format.borrow() {
            (sibling_for_format(&source_file, eff), eff)
        } else {
            (source_file, eff)
        };
        let quality = self.quality_for(out_fmt) as u8;
        let dimensions = result.dimensions;

        // Overwrite confirmation, except when saving over the open document
        // (SPEC §4): in-place saves of the file you opened never prompt.
        let in_place = dest.uri() == self.context.current_file.borrow().uri();
        if !in_place && dest.query_exists(None::<&gtk::gio::Cancellable>) {
            // GTK4 dialogs are non-blocking: confirm, then write from the callback.
            let me = self.clone();
            let dest_c = dest.clone();
            let result_c = result.clone();
            self.confirm_overwrite_async(&dest, move |proceed| {
                if proceed {
                    me.begin_write(dest_c, result_c, quality, out_fmt, dimensions);
                }
            });
        } else {
            self.begin_write(dest, result, quality, out_fmt, dimensions);
        }
    }

    /// Encode (unless the preview already encoded these bytes), profile-embed
    /// and write them to `dest` — all off the UI thread — showing the staged
    /// save progress overlay (SPEC §8).  Split out of `commit` so the
    /// (non-blocking) overwrite confirmation can call it from its callback.
    fn begin_write(
        &self,
        dest: File,
        result: std::sync::Arc<PipelineResult>,
        quality: u8,
        eff: ImageFormat,
        dimensions: (u32, u32),
    ) {
        self.busy.bar.set_label("Saving…");
        self.busy.bar.set_fraction(0.0);
        self.busy.start();
        // The only busy state that may defer exit (SPEC §4/§8).
        *self.busy.committing.borrow_mut() = true;

        let progress = std::sync::Arc::new(std::sync::Mutex::new(0.0f64));
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None::<Result<(), String>>));
        let encoded_bytes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // The encode portion of the bar advances against the pipeline's own
        // estimated encoded size (SPEC §7/§8); the write portion completes it.
        let estimate = result.estimated_size.map_or(0.0, |v| v as f64);
        let est_u64 = estimate as u64;
        // Encode-stage time ramp: a max-effort PNG encode of a large image
        // offers no incremental byte signal, so the bar also advances on
        // elapsed time scaled to the pixel count (~0.24 MP/s measured),
        // keeping it moving for any encoder (SPEC §8).
        let est_encode_secs =
            ((result.pixels.width() * result.pixels.height()) as f64 / 240_000.0).max(0.5);
        let encode_start = std::time::Instant::now();
        let p2 = progress.clone();
        let s2 = slot.clone();
        let e2 = encoded_bytes.clone();
        let w2 = writing.clone();
        let dest_for_write = dest.clone();
        std::thread::spawn(move || {
            // Encode, profile-embed and write all happen here (SPEC §8): the
            // determinate bar spans the whole commit and the window stays
            // responsive through it.
            let r = (|| -> Result<(), String> {
                let bytes = if eff == result.format && !result.encoded.is_empty() {
                    // Reusing the preview's bytes: the encode stage is done.
                    e2.store(est_u64, Ordering::Relaxed);
                    result.encoded.clone()
                } else {
                    let mut out = Vec::new();
                    encode_image_streaming(&result.pixels, eff, quality, &mut out, &e2)
                        .map_err(|e| e.to_string())?;
                    out
                };
                let bytes = embed_color_profile(&bytes, eff, &result.color_space);
                w2.store(true, std::sync::atomic::Ordering::Relaxed);
                save_file_contents_with_progress(&dest_for_write, &bytes, &p2)
                    .map_err(|e| e.to_string())
            })();
            *s2.lock().unwrap() = Some(r);
        });

        let me = self.clone();
        let dest_for_ui = dest.clone();
        let source_format_after = if eff != *self.source_format.borrow() {
            eff
        } else {
            *self.source_format.borrow()
        };
        let jpeg_quality_after = if eff == ImageFormat::Jpeg {
            self.quality_for(ImageFormat::Jpeg)
        } else {
            *self.source_jpeg_quality.borrow()
        };
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
            let write_fraction = *progress.lock().unwrap();
            let fraction = if writing.load(std::sync::atomic::Ordering::Relaxed) {
                0.9 + 0.1 * write_fraction
            } else {
                // Encode stage: flushed bytes against the estimate, or — when
                // the encoder buffers its output — the elapsed-time ramp, so
                // the bar moves either way (SPEC §8).  Capped at 0.9; the
                // write portion completes the bar.
                let bytes_frac = if estimate > 0.0 {
                    (encoded_bytes.load(std::sync::atomic::Ordering::Relaxed) as f64 / estimate)
                        .min(0.9)
                } else {
                    0.0
                };
                let time_frac =
                    (encode_start.elapsed().as_secs_f64() / est_encode_secs * 0.9).min(0.9);
                bytes_frac.max(time_frac)
            };
            me.busy.bar.set_fraction(fraction.clamp(0.0, 1.0));

            let done = slot.lock().unwrap().take();
            if let Some(done) = done {
                match done {
                    Ok(()) => {
                        *me.context.current_file.borrow_mut() = dest_for_ui.clone();
                        *me.context.dimensions.borrow_mut() = dimensions;
                        // The file on disk changed: drop the RAM copy of the
                        // source so the next pipeline re-reads it once (SPEC §8).
                        *me.source_cache.borrow_mut() = None;
                        // The saved file *is* the cropped region now: crop
                        // insets reset and the size tile follows (SPEC §3).
                        *me.seeding.borrow_mut() = true;
                        me.context.crop_top_row.set_value(0.0);
                        me.context.crop_left_row.set_value(0.0);
                        me.context.crop_right_row.set_value(0.0);
                        me.context.crop_bottom_row.set_value(0.0);
                        *me.seeding.borrow_mut() = false;
                        me.update_crop_view();
                        *me.source_format.borrow_mut() = source_format_after;
                        *me.source_jpeg_quality.borrow_mut() = jpeg_quality_after;
                        me.context
                            .window_title
                            .set_title(&file_display_name(&dest_for_ui));
                        me.context
                            .window_title
                            .set_subtitle(&subtitle_for(dimensions));
                        me.toast_overlay.add_toast(Toast::new(&format!(
                            "Saved {}",
                            file_display_name(&dest_for_ui)
                        )));
                        *me.busy.committing.borrow_mut() = false;
                        me.busy.finish();
                        me.update_gating();
                        me.refresh_convert_name();
                        // A quit requested mid-save is honoured now it succeeded.
                        if *me.context.pending_quit.borrow() {
                            *me.context.pending_quit.borrow_mut() = false;
                            me.context.application.quit();
                        }
                    }
                    Err(e) => {
                        // Failed save must not exit; show the error and stay up.
                        *me.context.pending_quit.borrow_mut() = false;
                        me.toast_overlay
                            .add_toast(Toast::new(&format!("Could not save: {e}")));
                        *me.busy.committing.borrow_mut() = false;
                        me.busy.finish();
                        me.update_gating();
                    }
                }
                return gtk::glib::ControlFlow::Break;
            }
            gtk::glib::ControlFlow::Continue
        });
    }
}

/// Sibling path of `file` with `format`'s extension (gvfs-safe).
fn sibling_for_format(file: &File, format: ImageFormat) -> File {
    let mut name = file
        .basename()
        .unwrap_or_else(|| PathBuf::from("edited-image"));
    name.set_extension(format_extension(format));
    match file.parent() {
        Some(parent) => parent.resolve_relative_path(&name),
        None => file.resolve_relative_path(&name),
    }
}

fn format_extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Png => "png",
        _ => "png",
    }
}

#[derive(Clone)]
struct ApplyContext {
    application: Application,
    current_file: Rc<RefCell<File>>,
    dimensions: Rc<RefCell<(u32, u32)>>,
    width_row: SpinRow,
    height_row: SpinRow,
    format_row: ComboRow,
    convert_name_row: ActionRow,
    convert_size_row: ActionRow,
    jpeg_scale: Scale,
    crop_top_row: SpinRow,
    crop_left_row: SpinRow,
    crop_right_row: SpinRow,
    crop_bottom_row: SpinRow,
    crop_size_row: ActionRow,
    rotation: Rc<RefCell<u32>>,
    flip_h: Rc<RefCell<bool>>,
    flip_v: Rc<RefCell<bool>>,
    baseline: Rc<RefCell<(u32, u32)>>,
    preview: ZoomView,
    window_title: WindowTitle,
    /// Set when the user asks to quit while a save is running; honoured once
    /// the save succeeds (see SPEC.md).
    pending_quit: Rc<RefCell<bool>>,
}

fn build_ui(app: &Application, file: &File) {
    let file_name = file_display_name(file);

    let current_file = Rc::new(RefCell::new(file.clone()));
    let dimensions = Rc::new(RefCell::new((0u32, 0u32)));

    let window_title = WindowTitle::new(&file_name, "Loading…");
    let header = HeaderBar::builder().title_widget(&window_title).build();

    let split_view = OverlaySplitView::new();
    split_view.set_sidebar_position(gtk::PackType::Start);
    split_view.set_min_sidebar_width(280.0);
    split_view.set_max_sidebar_width(380.0);
    split_view.set_show_sidebar(true);

    let toast_overlay = ToastOverlay::new();
    toast_overlay.set_child(Some(&split_view));

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header);

    let window = ApplicationWindow::builder()
        .application(app)
        .title(&file_name)
        .default_width(1100)
        .default_height(760)
        .content(&toolbar_view)
        .build();

    // ----- Main view: the zoomable preview, blank until the load lands. -----
    let preview = ZoomView::new();
    // A pan attempt in fit view explains itself (SPEC §6): the view has
    // nowhere to pan, so the drag pops a toast instead of doing nothing.
    let toast_for_hint = toast_overlay.clone();
    preview.set_pan_hint(std::boxed::Box::new(move || {
        toast_for_hint.add_toast(Toast::new(
            "Zoom in or out to pan — the picture is fitted to the window.",
        ));
    }));

    let main_stack = Stack::new();
    main_stack.set_hexpand(true);
    main_stack.set_vexpand(true);
    // Keep a sensible minimum so the window doesn't collapse while loading.
    main_stack.set_width_request(320);
    main_stack.set_height_request(240);
    main_stack.add_named(&preview.area, Some("image"));

    // Bottom overlay: the pulsating progress bar near the status/toast
    // area, shown while the preview pipeline or a commit runs (SPEC §8).
    // It never obscures the image.  The run's label is the bar's own
    // text: drawn inside the bar, which measures itself around it.
    let busy_bar = PulseBar::new();
    let overlay_box = Box::new(Orientation::Horizontal, 10);
    overlay_box.set_halign(Align::Center);
    overlay_box.set_valign(Align::End);
    overlay_box.set_margin_bottom(28);
    overlay_box.set_can_target(false);
    overlay_box.append(&busy_bar.wrap);
    overlay_box.set_visible(false);

    let root_overlay = gtk::Overlay::new();
    root_overlay.set_child(Some(&toast_overlay));

    // Error banner: shown (with a dismiss X) whenever the pipeline or a save
    // fails (SPEC §4); hidden again once a run succeeds.
    let error_bar = Box::new(Orientation::Horizontal, 10);
    error_bar.add_css_class("card");
    error_bar.set_halign(Align::Fill);
    error_bar.set_valign(Align::Start);
    error_bar.set_margin_start(18);
    error_bar.set_margin_end(18);
    error_bar.set_margin_top(12);
    let error_label = Label::new(None);
    error_label.set_wrap(true);
    error_label.set_xalign(0.0);
    error_label.set_hexpand(true);
    let error_close = Button::from_icon_name("window-close-symbolic");
    error_close.set_tooltip_text(Some("Dismiss"));
    error_close.set_valign(Align::Center);
    error_bar.append(&error_label);
    error_bar.append(&error_close);
    error_bar.set_visible(false);
    let error_bar_for_close = error_bar.clone();
    error_close.connect_clicked(move |_| error_bar_for_close.set_visible(false));
    root_overlay.add_overlay(&error_bar);

    // The busy bar overlays the *main view* and centres on it — not on the
    // whole window, whose left part is the utility pane.
    let main_overlay = gtk::Overlay::new();
    main_overlay.set_child(Some(&main_stack));
    main_overlay.add_overlay(&overlay_box);
    split_view.set_content(Some(&main_overlay));
    toolbar_view.set_content(Some(&root_overlay));

    // ----- Utility pane: disabled until the image has loaded. -----
    let pane = ScrolledWindow::new();
    pane.set_policy(PolicyType::Never, PolicyType::Automatic);
    pane.set_hexpand(false);
    pane.set_vexpand(true);
    pane.set_width_request(320);
    pane.set_sensitive(false);

    let pane_box = Box::new(Orientation::Vertical, 18);
    pane_box.set_margin_start(18);
    pane_box.set_margin_end(18);
    pane_box.set_margin_top(18);
    pane_box.set_margin_bottom(18);

    let operations = ListBox::new();
    operations.add_css_class("boxed-list");
    operations.set_selection_mode(SelectionMode::None);

    let baseline = Rc::new(RefCell::new((0u32, 0u32)));
    // Crop is listed first: it runs before every other operation (SPEC §3).
    let (
        crop_row,
        crop_select_btn,
        crop_top_row,
        crop_left_row,
        crop_right_row,
        crop_bottom_row,
        crop_size_row,
    ) = build_crop_operation(&dimensions);
    let (resize_row, width_row, height_row, _aspect_row) =
        build_resize_operation(&dimensions, &baseline);

    let (rotate_row, rotation, degree_buttons) = build_rotate_operation();
    let (flip_row, flip_h, flip_v, flip_buttons) = build_flip_operation();

    let (convert_row, format_row, jpeg_scale, convert_name_row, convert_size_row) =
        build_convert_operation(90.0);
    operations.append(&crop_row);
    operations.append(&resize_row);
    operations.append(&rotate_row);
    operations.append(&flip_row);
    operations.append(&convert_row);
    // Every row is a disclosure and all are disclosed by default (SPEC §3).
    crop_row.set_expanded(true);
    resize_row.set_expanded(true);
    rotate_row.set_expanded(true);
    flip_row.set_expanded(true);
    convert_row.set_expanded(true);

    pane_box.append(&operations);
    pane.set_child(Some(&pane_box));
    split_view.set_sidebar(Some(&pane));

    let apply_button = Button::with_label("Save");
    apply_button.add_css_class("suggested-action");
    apply_button.set_tooltip_text(Some("Save the image with the selected operations"));
    apply_button.set_sensitive(false);
    header.pack_end(&apply_button);

    // Non-default action next to Apply: choose where (and under what name) to
    // save the result.
    let save_as_button = Button::with_label("Save as");
    save_as_button.set_tooltip_text(Some("Choose a name and location to save the image"));
    save_as_button.set_sensitive(false);
    header.pack_end(&save_as_button);

    // (BusyState is created after the zoom controls so it can disable them.)

    let toggle_pane_button = Button::from_icon_name("sidebar-show-symbolic");
    toggle_pane_button.set_tooltip_text(Some("Toggle utility pane (F9)"));
    header.pack_start(&toggle_pane_button);
    let split_view_for_button = split_view.clone();
    toggle_pane_button.connect_clicked(move |_| {
        split_view_for_button.set_show_sidebar(!split_view_for_button.shows_sidebar());
    });

    // Zoom controls on the left of the header bar (HIG), spyglass style.
    let fit_button = Button::from_icon_name("zoom-fit-best-symbolic");
    fit_button.set_tooltip_text(Some("Fit view"));
    header.pack_start(&fit_button);
    let fit_view = preview.clone();
    fit_button.connect_clicked(move |_| fit_view.set_fit());

    let zoom_out_button = Button::from_icon_name("zoom-out-symbolic");
    zoom_out_button.set_tooltip_text(Some("Zoom out"));
    header.pack_start(&zoom_out_button);
    let zoom_out_view = preview.clone();
    zoom_out_button.connect_clicked(move |_| zoom_out_view.zoom_out());

    let actual_size_button = Button::from_icon_name("zoom-original-symbolic");
    actual_size_button.set_tooltip_text(Some("Actual size (100%)"));
    header.pack_start(&actual_size_button);
    let actual_view = preview.clone();
    actual_size_button.connect_clicked(move |_| actual_view.set_actual_size());

    let zoom_in_button = Button::from_icon_name("zoom-in-symbolic");
    zoom_in_button.set_tooltip_text(Some("Zoom in"));
    header.pack_start(&zoom_in_button);
    let zoom_in_view = preview.clone();
    zoom_in_button.connect_clicked(move |_| zoom_in_view.zoom_in());

    let busy = BusyState {
        apply: apply_button.clone(),
        save_as: save_as_button.clone(),
        interactions: vec![
            fit_button.clone().upcast::<gtk::Widget>(),
            zoom_out_button.clone().upcast::<gtk::Widget>(),
            actual_size_button.clone().upcast::<gtk::Widget>(),
            zoom_in_button.clone().upcast::<gtk::Widget>(),
            preview.area.clone().upcast::<gtk::Widget>(),
            crop_select_btn.clone().upcast::<gtk::Widget>(),
        ],
        overlay_box: overlay_box.clone(),
        bar: busy_bar.clone(),
        active: Rc::new(RefCell::new(false)),
        committing: Rc::new(RefCell::new(false)),
    };

    // GNOME HIG: F9 toggles a transient utility pane.
    let shortcut_controller = gtk::ShortcutController::new();
    shortcut_controller.set_scope(gtk::ShortcutScope::Managed);
    let split_view_for_f9 = split_view.clone();
    let toggle_action = gtk::CallbackAction::new(move |_, _| {
        split_view_for_f9.set_show_sidebar(!split_view_for_f9.shows_sidebar());
        gtk::glib::Propagation::Stop
    });
    shortcut_controller.add_shortcut(gtk::Shortcut::new(
        Some(gtk::KeyvalTrigger::new(
            gtk::gdk::Key::F9,
            gtk::gdk::ModifierType::empty(),
        )),
        Some(toggle_action),
    ));
    // Escape leaves crop selection mode (a no-op otherwise) (SPEC §3).
    let esc_btn = crop_select_btn.clone();
    let esc_action = gtk::CallbackAction::new(move |_, _| {
        esc_btn.set_active(false);
        gtk::glib::Propagation::Stop
    });
    shortcut_controller.add_shortcut(gtk::Shortcut::new(
        Some(gtk::KeyvalTrigger::new(
            gtk::gdk::Key::Escape,
            gtk::gdk::ModifierType::empty(),
        )),
        Some(esc_action),
    ));
    window.add_controller(shortcut_controller);

    let pending_quit = Rc::new(RefCell::new(false));
    let context = ApplyContext {
        application: app.clone(),
        current_file,
        dimensions,
        width_row,
        height_row,
        format_row,
        convert_name_row,
        convert_size_row,
        jpeg_scale,
        // Cloned: the selection-mode wiring below also owns handles.
        crop_top_row: crop_top_row.clone(),
        crop_left_row: crop_left_row.clone(),
        crop_right_row: crop_right_row.clone(),
        crop_bottom_row: crop_bottom_row.clone(),
        crop_size_row,
        rotation: rotation.clone(),
        flip_h: flip_h.clone(),
        flip_v: flip_v.clone(),
        baseline,
        preview: preview.clone(),
        window_title,
        pending_quit: pending_quit.clone(),
    };

    // Save / Save-as GActions: Ctrl+S / Ctrl+Shift+S trigger them and the
    // header buttons mirror their enabled state (SPEC §4).
    let save_action = gio::SimpleAction::new("save", None);
    let saveas_action = gio::SimpleAction::new("save-as", None);
    app.add_action(&save_action);
    app.add_action(&saveas_action);
    app.set_accels_for_action("app.save", &["<Control>s"]);
    app.set_accels_for_action("app.save-as", &["<Control><Shift>s"]);

    let controller = Controller {
        context: context.clone(),
        runner: PipelineRunner::new(),
        busy: busy.clone(),
        toast_overlay: toast_overlay.clone(),
        source_format: Rc::new(RefCell::new(ImageFormat::Png)),
        source_jpeg_quality: Rc::new(RefCell::new(90)),
        source_cache: Rc::new(RefCell::new(None)),
        schedule_gen: Rc::new(RefCell::new(0)),
        pending_job: Rc::new(RefCell::new(false)),
        last_change: Rc::new(RefCell::new(std::time::Instant::now())),
        seeding: Rc::new(RefCell::new(false)),
        error_bar: error_bar.clone(),
        error_label: error_label.clone(),
        error_active: Rc::new(RefCell::new(false)),
        window: window.clone(),
        save_action: save_action.clone(),
        saveas_action: saveas_action.clone(),
    };

    // Exit policy (SPEC §4/§8): only an in-flight SAVE defers exit — its
    // bytes must land, and a quit requested mid-save is honoured when the save
    // completes.  A preview pipeline in flight is cancelled and the window
    // closes at once: quitting must never wait on a preview worker.  (One
    // image per process today, so closing this window quits it; a multi-window
    // future would scope this to the one window's controller.)
    window.connect_close_request({
        let busy = busy.clone();
        let pending_quit = pending_quit.clone();
        let runner = controller.runner.clone();
        move |_window| {
            if *busy.committing.borrow() {
                *pending_quit.borrow_mut() = true;
                return gtk::glib::Propagation::Stop;
            }
            if *busy.active.borrow() {
                // Cancel the in-flight preview worker; it aborts at its next
                // stage boundary and the process is exiting regardless.
                runner.cancel.lock().unwrap().store(true, Ordering::Relaxed);
            }
            gtk::glib::Propagation::Proceed
        }
    });

    // Crop controls restart the preview and re-evaluate the gating, like the
    // other operations (SPEC §3/§4).
    for row in [
        controller.context.crop_top_row.clone(),
        controller.context.crop_left_row.clone(),
        controller.context.crop_right_row.clone(),
        controller.context.crop_bottom_row.clone(),
    ] {
        row.connect_value_notify({
            let c = controller.clone();
            move |_| {
                if *c.seeding.borrow() {
                    return;
                }
                c.schedule();
                c.update_gating();
                c.update_crop_view();
            }
        });
    }

    // The region button toggles selection mode: crosshair + rubber band, and
    // every zoom/pan affordance goes insensitive while it is on (SPEC §3).
    crop_select_btn.connect_toggled({
        let view = preview.clone();
        let btns = [
            fit_button.clone(),
            zoom_out_button.clone(),
            actual_size_button.clone(),
            zoom_in_button.clone(),
        ];
        move |b| {
            let on = b.is_active();
            view.set_selecting(on);
            for btn in &btns {
                btn.set_sensitive(!on);
            }
        }
    });

    // A finished band fills the insets; a zero-sized one cancels. Either way
    // the button un-presses, which leaves the mode through the toggled above.
    let dims_for_finalize = context.dimensions.clone();
    let finalize_top = crop_top_row.clone();
    let finalize_left = crop_left_row.clone();
    let finalize_right = crop_right_row.clone();
    let finalize_bottom = crop_bottom_row.clone();
    let finalize_btn = crop_select_btn.clone();
    preview.set_finalize(std::boxed::Box::new(
        move |band: Option<(u32, u32, u32, u32)>| {
            let (w, h) = *dims_for_finalize.borrow();
            if let Some((left, top, right, bottom)) = band {
                // The band is measured on the preview as displayed — the
                // current cropped result — so it is composed with the insets
                // already applied (SPEC §3): re-picking crops the visible
                // region, never the whole source again.
                let (cl, ct, cr, cb) = clamped_crop_insets(
                    finalize_left.value(),
                    finalize_top.value(),
                    finalize_right.value(),
                    finalize_bottom.value(),
                    w,
                    h,
                );
                let left = cl + left;
                let top = ct + top;
                let right = cr + right;
                let bottom = cb + bottom;
                finalize_top.set_value(f64::from(top));
                finalize_left.set_value(f64::from(left));
                finalize_right.set_value(f64::from(right));
                finalize_bottom.set_value(f64::from(bottom));
            }
            finalize_btn.set_active(false);
        },
    ));

    // Any operation-control change cancels the in-flight preview and restarts
    // it (coalesced at 550 ms), and re-evaluates the Apply/Save as gating.
    // Rotate: mutually exclusive, depressed while selected (SPEC §3).  An
    // operation is active exactly when its controls are non-default, so the
    // controls need no gate — selecting a degree activates, None deactivates.
    let all_degrees = degree_buttons.clone();
    for (button, deg) in &degree_buttons {
        let deg = *deg;
        let c = controller.clone();
        let all = all_degrees.clone();
        button.connect_clicked(move |b| {
            // Clicking the depressed button undoes the rotation; clicking
            // another makes it the single selected one.
            let next = if b.is_active() { deg } else { 0 };
            *c.context.rotation.borrow_mut() = next;
            for (other, odeg) in &all {
                other.set_active(*odeg == next);
            }
            c.schedule();
            c.update_gating();
        });
    }
    // Flip: the two toggles are independent of each other (SPEC §3).
    for (i, toggle) in flip_buttons.iter().enumerate() {
        let c = controller.clone();
        toggle.connect_clicked(move |t| {
            let on = t.is_active();
            if i == 0 {
                *c.context.flip_h.borrow_mut() = on;
            } else {
                *c.context.flip_v.borrow_mut() = on;
            }
            c.schedule();
            c.update_gating();
        });
    }
    controller.context.width_row.connect_value_notify({
        let c = controller.clone();
        move |_| {
            if *c.seeding.borrow() {
                return;
            }
            c.schedule();
            c.update_gating();
        }
    });
    controller.context.height_row.connect_value_notify({
        let c = controller.clone();
        move |_| {
            if *c.seeding.borrow() {
                return;
            }
            c.schedule();
            c.update_gating();
        }
    });
    controller.context.format_row.connect_selected_notify({
        let c = controller.clone();
        move |_| {
            if *c.seeding.borrow() {
                return;
            }
            c.schedule();
            c.update_gating();
            c.refresh_convert_name();
        }
    });
    controller
        .context
        .jpeg_scale
        .adjustment()
        .connect_value_notify({
            let c = controller.clone();
            move |_| {
                if *c.seeding.borrow() {
                    return;
                }
                c.schedule();
                c.update_gating();
            }
        });

    save_action.connect_activate({
        let c = controller.clone();
        move |_, _| c.commit(None)
    });
    saveas_action.connect_activate({
        let c = controller.clone();
        let w = window.clone();
        move |_, _| c.open_save_as(&w)
    });
    apply_button.connect_clicked({
        let a = save_action.clone();
        move |_| a.activate(None)
    });
    save_as_button.connect_clicked({
        let a = saveas_action.clone();
        move |_| a.activate(None)
    });

    window.present();

    start_async_load(file, &controller, &main_stack, &pane, &toast_overlay);
}

/// Kick off a background load and, on completion, populate the UI and re-enable
/// the utility pane.
fn start_async_load(
    file: &File,
    controller: &Controller,
    main_stack: &Stack,
    pane: &ScrolledWindow,
    toast_overlay: &ToastOverlay,
) {
    let uri = file.uri();
    let shared = std::sync::Arc::new(std::sync::Mutex::new(
        None::<Result<(LoadedSource, Option<(Vec<u8>, u32, u32)>), String>>,
    ));
    let worker_shared = shared.clone();

    // The bottom bar pulses with the file's name while the decode runs
    // (SPEC §5/§8); the old centred spinner is gone.  Only the overlay is
    // shown here — the buttons keep their load-time insensitivity, which
    // BusyState::finish() would wrongly re-light.
    controller.busy.bar.set_label("Loading…");
    controller.busy.bar.set_pulse_mode();
    controller.busy.overlay_box.set_visible(true);

    std::thread::spawn(move || {
        // The load worker also does the display-referred conversion and the
        // pixel→cairo surface build (SPEC §8): the UI thread only swaps the
        // prepared pixmap in, so revealing the image never blocks the UI.
        let result = load_from_uri(&uri).map(|source| {
            let displayed = source.color_space.display_referred(&source.image);
            let data = preview_surface_data(displayed.as_ref().unwrap_or(&source.image), &|| false);
            (source, data)
        });
        *worker_shared.lock().unwrap() = Some(result);
    });

    let controller = controller.clone();
    let main_stack = main_stack.clone();
    let pane = pane.clone();
    let toast_overlay = toast_overlay.clone();

    // Poll for the worker's result on the UI thread; the bottom bar keeps
    // pulsing while the load happens off-thread (SPEC §5).
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(30), move || {
        let taken = shared.lock().unwrap().take();
        match taken {
            Some(Ok((source, surface))) => {
                // Keep the decoded source in RAM for every later pipeline run
                // (SPEC §8) instead of letting it drop with the load.
                let source = std::sync::Arc::new(source);
                *controller.source_cache.borrow_mut() = Some(source.clone());
                timing_log("populate_begin");
                populate_after_load(&controller, &source, &main_stack, &pane, surface);
                timing_log("populate_end");
                controller.busy.overlay_box.set_visible(false);
            }
            Some(Err(error)) => {
                toast_overlay.add_toast(Toast::new(&format!("Could not open image: {error}")));
                controller.busy.overlay_box.set_visible(false);
            }
            None => {
                controller.busy.pulse();
                return gtk::glib::ControlFlow::Continue;
            }
        }
        gtk::glib::ControlFlow::Break
    });
}

/// Seed the controls from the source, reveal the preview, and re-enable the
/// utility pane.
fn populate_after_load(
    controller: &Controller,
    source: &LoadedSource,
    main_stack: &Stack,
    pane: &ScrolledWindow,
    surface: Option<(Vec<u8>, u32, u32)>,
) {
    let context = &controller.context;
    let dimensions = source.image.dimensions();
    *context.dimensions.borrow_mut() = dimensions;
    *context.baseline.borrow_mut() = dimensions;
    *controller.source_format.borrow_mut() = source.format;

    // Seed without scheduling a preview pipeline (the values are the source's
    // own, so there is nothing to recompute yet).
    *controller.seeding.borrow_mut() = true;
    context.width_row.set_value(f64::from(dimensions.0));
    context.height_row.set_value(f64::from(dimensions.1));

    // Crop: insets start at zero (whole image), maxima follow the source,
    // and the size tile shows the coordinate space (SPEC §3).
    context
        .crop_left_row
        .adjustment()
        .set_upper(f64::from(dimensions.0.max(1)));
    context
        .crop_right_row
        .adjustment()
        .set_upper(f64::from(dimensions.0.max(1)));
    context
        .crop_top_row
        .adjustment()
        .set_upper(f64::from(dimensions.1.max(1)));
    context
        .crop_bottom_row
        .adjustment()
        .set_upper(f64::from(dimensions.1.max(1)));
    context.crop_top_row.set_value(0.0);
    context.crop_left_row.set_value(0.0);
    context.crop_right_row.set_value(0.0);
    context.crop_bottom_row.set_value(0.0);
    context
        .crop_size_row
        .set_subtitle(&subtitle_for(dimensions));

    // Seed the Convert sliders from the source's own encoding where cheap.
    let jpeg_default: u32 = if source.format == ImageFormat::Jpeg {
        u32::from(jpeg_quality_from_bytes(&source.bytes).unwrap_or(90))
    } else {
        90
    };
    *controller.source_jpeg_quality.borrow_mut() = jpeg_default;
    context.jpeg_scale.set_value(f64::from(jpeg_default));
    // Seed the Convert combo to the source's own format: Convert's "off"
    // state is the source's format/quality (SPEC §3 common rules), so a
    // freshly loaded image has no active Convert, the Save buttons stay
    // insensitive (§4), and the "Saves as" tile stays hidden (§3).
    context
        .format_row
        .set_selected(if source.format == ImageFormat::Jpeg {
            0
        } else {
            1
        });
    *controller.seeding.borrow_mut() = false;
    controller.update_crop_view();

    // Display-referred preview (SPEC §8): profiled sources show sRGB-converted
    // pixels; sRGB sources show the source pixels unchanged.  The conversion
    // and the cairo surface were built on the load worker; the UI thread only
    // swaps the pixmap in (SPEC §8: revealing an image never blocks the UI).
    match surface {
        Some((data, w, h)) => context.preview.set_preview(data, w, h, true),
        None => {
            // Conversion failed on the worker (OOM): last-resort fallback
            // converts here.
            let displayed = source.color_space.display_referred(&source.image);
            if let Some((data, w, h)) =
                preview_surface_data(displayed.as_ref().unwrap_or(&source.image), &|| false)
            {
                context.preview.set_preview(data, w, h, true);
            }
        }
    }
    main_stack.set_visible_child_name("image");
    context.window_title.set_subtitle(&subtitle_for(dimensions));

    pane.set_sensitive(true);
    // No operations are checked yet, so Apply/Save as stay insensitive until
    // the user checks one that would change the image (SPEC §4).
    controller.update_gating();
    controller.refresh_convert_name();
}

#[allow(clippy::type_complexity)]
fn build_crop_operation(
    dimensions: &Rc<RefCell<(u32, u32)>>,
) -> (
    ExpanderRow,
    ToggleButton,
    SpinRow,
    SpinRow,
    SpinRow,
    SpinRow,
    ActionRow,
) {
    let row = ExpanderRow::builder()
        .title("Crop")
        .subtitle("Cut to a region")
        .build();

    // The region picker stays depressed while the selection mode is on
    // (SPEC §3); zoom/pan are suspended for its duration.
    let select_btn = ToggleButton::new();
    select_btn.set_icon_name("edit-select-all-symbolic");
    select_btn.set_tooltip_text(Some("Select a region"));
    // Reset crop: zeroes every inset so the crop starts over from the whole
    // image (SPEC §3).  Beside the region picker, and gated with it — the row
    // greys out when Crop is unchecked.
    let reset_btn = Button::from_icon_name("view-refresh-symbolic");
    reset_btn.set_tooltip_text(Some("Reset crop"));
    let select_box = gtk::Box::new(Orientation::Horizontal, 6);
    select_box.set_halign(Align::Center);
    select_box.append(&select_btn);
    select_box.append(&reset_btn);
    let select_row = adw::PreferencesRow::new();
    select_row.set_child(Some(&select_box));

    let (img_w, img_h) = *dimensions.borrow();
    let upper_w = f64::from(img_w.max(1));
    let upper_h = f64::from(img_h.max(1));

    let top_row = SpinRow::with_range(0.0, upper_h, 1.0);
    top_row.set_title("Top");
    top_row.set_digits(0);
    top_row.set_numeric(true);
    let left_row = SpinRow::with_range(0.0, upper_w, 1.0);
    left_row.set_title("Left");
    left_row.set_digits(0);
    left_row.set_numeric(true);
    let bottom_row = SpinRow::with_range(0.0, upper_h, 1.0);
    bottom_row.set_title("Bottom");
    bottom_row.set_digits(0);
    bottom_row.set_numeric(true);
    let right_row = SpinRow::with_range(0.0, upper_w, 1.0);
    right_row.set_title("Right");
    right_row.set_digits(0);
    right_row.set_numeric(true);

    // Tile showing the size the crop will produce (SPEC §3); seeded and
    // refreshed by the controller as the insets change.
    let size_row = ActionRow::new();
    size_row.set_title("Cropped size");

    row.add_row(&select_row);
    row.add_row(&top_row);
    row.add_row(&left_row);
    row.add_row(&bottom_row);
    row.add_row(&right_row);
    row.add_row(&size_row);

    // Resetting zeroes every inset; the value-notify wiring restarts the
    // preview and re-anchors the resize base (SPEC §3).
    {
        let reset_top = top_row.clone();
        let reset_left = left_row.clone();
        let reset_right = right_row.clone();
        let reset_bottom = bottom_row.clone();
        reset_btn.connect_clicked(move |_| {
            reset_top.set_value(0.0);
            reset_left.set_value(0.0);
            reset_right.set_value(0.0);
            reset_bottom.set_value(0.0);
        });
    }

    (
        row, select_btn, top_row, left_row, right_row, bottom_row, size_row,
    )
}

fn build_resize_operation(
    dimensions: &Rc<RefCell<(u32, u32)>>,
    baseline: &Rc<RefCell<(u32, u32)>>,
) -> (ExpanderRow, SpinRow, SpinRow, SwitchRow) {
    let row = ExpanderRow::builder()
        .title("Resize")
        .subtitle("Change the image dimensions")
        .build();

    let (width, height) = *dimensions.borrow();

    let width_row = SpinRow::with_range(1.0, 20000.0, 1.0);
    width_row.set_title("Width");
    width_row.set_digits(0);
    width_row.set_numeric(true);
    width_row.set_value(f64::from(width).max(1.0));

    let height_row = SpinRow::with_range(1.0, 20000.0, 1.0);
    height_row.set_title("Height");
    height_row.set_digits(0);
    height_row.set_numeric(true);
    height_row.set_value(f64::from(height).max(1.0));

    let linked = Rc::new(RefCell::new(true));
    let updating = Rc::new(RefCell::new(false));

    let aspect_row = SwitchRow::new();
    aspect_row.set_title("Keep proportions");
    aspect_row.set_active(true);

    // Quick-scale presets: 1× / 0.5× / 0.25× of the image's original size, so
    // common reductions can be dialled without typing (SPEC §3). No title: the
    // buttons are self-explanatory; linked + zero spacing keeps them tight.
    let preset_row = adw::PreferencesRow::new();
    let preset_box = gtk::Box::new(Orientation::Horizontal, 0);
    preset_box.add_css_class("linked");
    preset_box.set_hexpand(true);
    preset_box.set_halign(Align::Center);
    for (label, factor, tooltip) in [
        ("1:1", 1.0f64, "Reset to the base size (1:1)"),
        ("½", 0.5, "Half size"),
        ("¼", 0.25, "Quarter size"),
    ] {
        let button = gtk::Button::with_label(label);
        button.set_tooltip_text(Some(tooltip));
        let width_row_p = width_row.clone();
        let height_row_p = height_row.clone();
        let updating_p = updating.clone();
        let baseline_p = baseline.clone();
        button.connect_clicked(move |_| {
            let (base_w, base_h) = *baseline_p.borrow();
            if base_w == 0 || base_h == 0 {
                return;
            }
            let w = ((f64::from(base_w) * factor).round() as u32).clamp(1, 20000);
            let h = ((f64::from(base_h) * factor).round() as u32).clamp(1, 20000);
            *updating_p.borrow_mut() = true;
            width_row_p.set_value(f64::from(w));
            height_row_p.set_value(f64::from(h));
            *updating_p.borrow_mut() = false;
        });
        preset_box.append(&button);
    }
    // More: the fit-in-box presets in a popover, labels oriented to the
    // effective base's aspect (SPEC §3).  Picking one sets both spinners
    // under the updating guard (as the quick presets do); the rows' value
    // notify schedules the pipeline and re-gates Save.
    // MenuButton natively parents its popover: in GTK4 a popover attaches
    // through widget parentage and the parent must present it, which
    // GtkMenuButton does for us (a plain Button would need a subclass).
    let more_button = gtk::MenuButton::new();
    // Not "More…": the MenuButton draws its own dropdown arrow, and a
    // trailing ellipsis would collide with the progress bar's stage labels
    // (SPEC §8), which the e2e lane identifies by that suffix.
    more_button.set_label("More");
    more_button.set_tooltip_text(Some("More fit-to-size presets"));
    let popover = gtk::Popover::new();
    let pop_box = gtk::Box::new(Orientation::Vertical, 6);
    pop_box.set_margin_top(12);
    pop_box.set_margin_bottom(12);
    pop_box.set_margin_start(12);
    pop_box.set_margin_end(12);
    let boxes = [(640u32, 480u32), (1280, 720), (1920, 1080)];
    let mut pop_buttons: Vec<gtk::Button> = Vec::new();
    for (long, short) in boxes {
        let button = gtk::Button::with_label("");
        button.connect_clicked({
            let width_row_p = width_row.clone();
            let height_row_p = height_row.clone();
            let updating_p = updating.clone();
            let baseline_p = baseline.clone();
            let linked_p = linked.clone();
            let popover_p = popover.clone();
            move |_| {
                let (base_w, base_h) = *baseline_p.borrow();
                let (w, h) = fit_preset_target(base_w, base_h, long, short, *linked_p.borrow());
                *updating_p.borrow_mut() = true;
                width_row_p.set_value(f64::from(w));
                height_row_p.set_value(f64::from(h));
                *updating_p.borrow_mut() = false;
                popover_p.popdown();
            }
        });
        pop_box.append(&button);
        pop_buttons.push(button);
    }
    popover.set_child(Some(&pop_box));
    more_button.set_popover(Some(&popover));
    // Labels follow the effective base's orientation at open time.
    popover.connect_show({
        let baseline_p = baseline.clone();
        move |_| {
            let (w, h) = *baseline_p.borrow();
            let landscape = w >= h;
            for (button, (long, short)) in pop_buttons.iter().zip(boxes) {
                let (a, b) = if landscape {
                    (long, short)
                } else {
                    (short, long)
                };
                button.set_label(&format!("{a}×{b}"));
            }
        }
    });
    preset_box.append(&more_button);
    preset_row.set_child(Some(&preset_box));

    row.add_row(&width_row);
    row.add_row(&height_row);
    row.add_row(&aspect_row);
    row.add_row(&preset_row);

    aspect_row.connect_active_notify({
        let linked = linked.clone();
        let updating = updating.clone();
        let width_row = width_row.clone();
        let height_row = height_row.clone();
        let baseline = baseline.clone();
        move |switch| {
            *linked.borrow_mut() = switch.is_active();
            if switch.is_active() {
                // Re-snapping to the source's proportions: keep the width,
                // re-derive the height from the original aspect ratio.
                let (base_w, base_h) = *baseline.borrow();
                if base_w > 0 && base_h > 0 {
                    let w = clamp_dimension(width_row.value());
                    let h = ((f64::from(w) * f64::from(base_h) / f64::from(base_w)).round() as u32)
                        .clamp(1, 20000);
                    *updating.borrow_mut() = true;
                    height_row.set_value(f64::from(h));
                    *updating.borrow_mut() = false;
                }
            }
        }
    });

    width_row.connect_value_notify({
        let height_row = height_row.clone();
        let baseline = baseline.clone();
        let linked = linked.clone();
        let updating = updating.clone();

        move |row| {
            if *updating.borrow() || !*linked.borrow() {
                return;
            }

            // Aspect scales against the effective base (post-crop while Crop
            // is checked), not the source (SPEC §3).
            let (source_width, source_height) = *baseline.borrow();
            let new_width = clamp_dimension(row.value());
            let new_height = scale_dimension(new_width, source_width, source_height);

            *updating.borrow_mut() = true;
            height_row.set_value(f64::from(new_height));
            *updating.borrow_mut() = false;
        }
    });

    height_row.connect_value_notify({
        let width_row = width_row.clone();
        let baseline = baseline.clone();
        let linked = linked.clone();
        let updating = updating.clone();

        move |row| {
            if *updating.borrow() || !*linked.borrow() {
                return;
            }

            let (source_width, source_height) = *baseline.borrow();
            let new_height = clamp_dimension(row.value());
            let new_width = scale_dimension(new_height, source_height, source_width);

            *updating.borrow_mut() = true;
            width_row.set_value(f64::from(new_width));
            *updating.borrow_mut() = false;
        }
    });

    (row, width_row, height_row, aspect_row)
}

#[allow(clippy::type_complexity)]
/// Rotate as its own operation: mutually exclusive degree buttons, depressed
/// while selected, with an explicit "None" (SPEC §3).
fn build_rotate_operation() -> (ExpanderRow, Rc<RefCell<u32>>, Vec<(gtk::ToggleButton, u32)>) {
    let row = ExpanderRow::builder()
        .title("Rotate")
        .subtitle("Turn the image in 90° steps")
        .build();

    let rotation: Rc<RefCell<u32>> = Rc::new(RefCell::new(0));
    let rotate_box = gtk::Box::new(Orientation::Horizontal, 0);
    rotate_box.add_css_class("linked");
    rotate_box.set_hexpand(true);
    rotate_box.set_halign(Align::Center);
    let mut degree_buttons = Vec::new();
    for (label, deg, tooltip) in [
        ("None", 0u32, "No rotation"),
        ("90°", 90, "Rotate 90° clockwise"),
        ("180°", 180, "Rotate 180°"),
        ("270°", 270, "Rotate 270° clockwise"),
    ] {
        let button = gtk::ToggleButton::with_label(label);
        button.set_tooltip_text(Some(tooltip));
        // "None" starts depressed: no rotation until one is picked.
        button.set_active(deg == 0);
        rotate_box.append(&button);
        degree_buttons.push((button, deg));
    }
    let rotate_row = adw::PreferencesRow::new();
    rotate_row.set_child(Some(&rotate_box));
    row.add_row(&rotate_row);
    (row, rotation, degree_buttons)
}

/// Flip as its own operation: two independent push-in/push-out toggles
/// (SPEC §3).
#[allow(clippy::type_complexity)]
fn build_flip_operation() -> (
    ExpanderRow,
    Rc<RefCell<bool>>,
    Rc<RefCell<bool>>,
    Vec<gtk::ToggleButton>,
) {
    let row = ExpanderRow::builder()
        .title("Flip")
        .subtitle("Mirror the image on either axis")
        .build();

    let flip_h: Rc<RefCell<bool>> = Rc::new(RefCell::new(false));
    let flip_v: Rc<RefCell<bool>> = Rc::new(RefCell::new(false));
    let flip_box = gtk::Box::new(Orientation::Horizontal, 0);
    flip_box.add_css_class("linked");
    flip_box.set_hexpand(true);
    flip_box.set_halign(Align::Center);
    let flip_h_btn = ToggleButton::new();
    flip_h_btn.set_icon_name("object-flip-horizontal-symbolic");
    flip_h_btn.set_tooltip_text(Some("Flip horizontally"));
    let flip_v_btn = ToggleButton::new();
    flip_v_btn.set_icon_name("object-flip-vertical-symbolic");
    flip_v_btn.set_tooltip_text(Some("Flip vertically"));
    flip_box.append(&flip_h_btn);
    flip_box.append(&flip_v_btn);
    let flip_row = adw::PreferencesRow::new();
    flip_row.set_child(Some(&flip_box));
    row.add_row(&flip_row);
    (row, flip_h, flip_v, vec![flip_h_btn, flip_v_btn])
}

fn build_convert_operation(
    jpeg_quality: f64,
) -> (ExpanderRow, ComboRow, Scale, ActionRow, ActionRow) {
    let row = ExpanderRow::builder()
        .title("Convert")
        .subtitle("Choose a format and compression")
        .build();

    let format_row = ComboRow::new();
    format_row.set_title("Format");
    format_row.set_model(Some(&StringList::new(&["JPEG", "PNG"])));
    format_row.set_selected(0);

    let jpeg_row = ActionRow::new();
    jpeg_row.set_title("JPEG quality");
    let jpeg_scale = Scale::with_range(Orientation::Horizontal, 1.0, 100.0, 1.0);
    jpeg_scale.set_draw_value(true);
    jpeg_scale.set_value(jpeg_quality);
    jpeg_scale.set_hexpand(true);
    jpeg_row.add_suffix(&jpeg_scale);

    // Third tile: the predicted file size of the result (SPEC §7), below the
    // quality slider; an em dash until the first pipeline result lands.
    let size_row = ActionRow::new();
    size_row.set_title("Estimated size");
    size_row.set_subtitle("—");

    // Fourth tile: the new file name the result will be saved under when the
    // format actually changes (SPEC §3); hidden while it would not change.
    let name_row = ActionRow::new();
    name_row.set_title("Saves as");
    name_row.set_visible(false);

    row.add_row(&format_row);
    row.add_row(&jpeg_row);
    row.add_row(&size_row);
    row.add_row(&name_row);

    let jpeg_row_v = jpeg_row.clone();
    format_row.connect_selected_notify(move |row| {
        jpeg_row_v.set_visible(row.selected() == 0);
    });

    (row, format_row, jpeg_scale, name_row, size_row)
}

/// Pick an output format from a destination file's extension, falling back to
/// the source format when the extension is unknown.
fn image_format_for_file(file: &File, fallback: ImageFormat) -> ImageFormat {
    file.basename()
        .as_deref()
        .and_then(|name| name.extension())
        .and_then(|ext| ext.to_str())
        .and_then(ImageFormat::from_extension)
        .unwrap_or(fallback)
}

fn clamp_dimension(value: f64) -> u32 {
    value.round().clamp(1.0, 20000.0) as u32
}

fn scale_dimension(value: u32, from: u32, to: u32) -> u32 {
    if from == 0 {
        return value;
    }

    let scaled = f64::from(value) * f64::from(to) / f64::from(from);
    scaled.round().clamp(1.0, 20000.0) as u32
}

fn subtitle_for(dimensions: (u32, u32)) -> String {
    format!("{} × {} px", dimensions.0, dimensions.1)
}
