# To-do items

**You will do all this work in a separate branch named `pipeline-experiments`.**

## GEGL

Consider adopting GEGL for image manip pipeline.  We may have to vendor (exceptionally) the gegl 0.4.0 crates because they are not in Fedora (not yet).  The main aim is to make a responsive, fast application that preserves the image quality during operations, and allows us to add way more operations in the future.

My other LLM says:

GEGL (Generic Graphics Library) is built specifically as a non-destructive, node-based image processing engine (powering GIMP 3), making it well suited for complex pipelines where memory efficiency and color accuracy matter.

Core Architectural Strengths

• Non-destructive DAG (Directed Acyclic Graph) execution. You connect operations as nodes in a graph rather than mutating pixel buffers in place. Parameters on earlier nodes can be tweaked at any time without rebuilding or undoing downstream steps.
• Demand-driven, region-of-interest (ROI) evaluation. Instead of rendering the entire image on every change, GEGL computes only the rectangular subregion requested by the output (such as the visible viewport) and caches intermediate subgraphs.
• Larger-than-RAM image handling. GeglBuffer uses a tiled, sparse backend that swaps tiles to disk transparently, allowing you to process massive high-resolution canvases without exhausting system memory.
• 32-bit floating-point linear-light pipeline. Most internal operations run in linear scRGB (RGBA float), preventing banding and gamma-induced color shifts during heavy compositing or filter chains.
• Automatic color-space translation via babl. Each operation declares the exact pixel format it expects, and babl automatically handles SIMD-accelerated conversions between 8-bit, 16-bit, 32-bit float, and custom color models.
• Built-in concurrency and hardware acceleration. Pipelines support multi-threaded CPU execution, on-demand tiled mipmaps for fast zoomed-out previews, and optional OpenCL GPU acceleration.
• Rich operation library & introspectability. Out of the box, GEGL provides hundreds of loaders, savers, color adjustments, transforms, and filters—all with introspectable metadata (types, ranges, UI hints) that can automatically generate UI controls or run via text-based graph syntax.

When to Think Twice

• Pure-Rust ergonomics: Because GEGL is a C/GObject library, using it from Rust involves GObject lifecycle management, sparse Rust-specific documentation, and system library dependencies.
• Simple batch tasks: If you only need basic resizing, cropping, or format conversion without interactive graph editing or huge canvases, pure-Rust crates like image or fast_image_resize are much lighter and easier to deploy.
If you share what kind of application you're building (interactive editor, CLI batch processor, or backend service) and your performance or licensing constraints, I can compare GEGL against pure-Rust alternatives for your setup.

## Color accuracy during image operations

My other LLM says:

-------------

Naive resizing distorts image color through **pixel dropping or copying**, **unintended color mixing across edges**, and **gamma/color-space errors**—leaving you with blocky shifts, washed-out or muddy transitions, or darker/warmer casts.

What shows up depends on how the resizer handles the grid:

-   **Nearest-neighbor (copying or skipping pixels):** Keeps original RGB values locally instead of blending, which turns smooth color changes into chunky blocks and can wipe out tiny highlights or accent tones when shrinking.

-   **Averaging in the wrong color space (sRGB vs. linear):** Filtering gamma-encoded sRGB values directly (instead of converting to linear light first) skews brightness weights—commonly darkening shadows, shifting midtones, or diluting saturated hues.

-   **Edge bleeding and color fringing:** Wider filters (like bilinear or bicubic) mix neighboring pixels across sharp boundaries, creating intermediate shades that look like haze, halos, or muddy borders—especially around high-contrast text, UI elements, or compressed JPEG blocks.

-   **Aliasing and moiré shifts:** Downscaling without proper pre-filtering folds high-frequency patterns back into false rainbow bands or shimmer along fine stripes or fabrics.

-   **Compression-artifact amplification:** Resizing an already-compressed JPEG resamples its 8×8 block boundaries and chroma subsampling, making color blotches and edge halos much more obvious.

If you share the **source format** (photo, pixel art, screenshot, compressed JPEG), **direction** (upscale or downscale), and **target tool/pipeline**, I can point out the exact color trap to avoid and how to resample it cleanly.

-------------

Can we come up with a plan to avoid this issue?  I'm thinking the color space needs to be changed prior to scaling the image, and then inverted once the image has been scaled.  Not sure how GdkPixbuf deals with this shit, or which pipeline you're using.  We might have to think about using GEGL or looking at how other apps like GIMP deal with this.  And we'll need tests for the algorithms themselves.

## Verify pinch-to-zoom on real touchpad hardware

Pinch-to-zoom (`GtkGestureZoom`, SPEC §6): the cumulative-scale → delta maths
is unit-tested (`PinchZoomTracker` in `editing.rs`), but no headless harness
can produce touchpad pinch events — AT-SPI exposes widgets and actions, not
touch synthesis — so the gesture wiring itself is only reasoned about. On a laptop with a touchpad (or a
touchscreen), open an image and pinch: the view should zoom about the pinch
centroid, clamped like the wheel zoom. Also check the pulse bar's side-to-side
sweep reads well at 60 Hz.

## Headless display tests

Soon we will have to add tests that use a display headlessly — driving the real
GTK UI with no human and no real session — together with the requisite packages
to make that work.

- Run the real binary under Xvfb (or nested Xephyr) with a private D-Bus session
  and a hand-started AT-SPI stack, driving it through the accessibility tree;
  this repo already scaffolds the harness in `scripts/gtk-e2e.sh` +
  `scripts/gtk-e2e-driver.py` (patterned after nextcloud-album-sync).
- Cover the common code paths headlessly: selecting operations, saving, and
  error cases such as saving to a read-only file.
- Add the requisite packages so a bare agent / CI can run them: Xvfb
  (xorg-x11-server-Xvfb), at-spi2-core (registry + accessibility bus),
  python3-gobject for the Atspi driver, xdotool, and ImageMagick for screenshot
  evidence; wire them into the test lane.
- Keep plain `cargo test` display-free; the display-driven suite is its own lane
  that opts in when a display is available.
