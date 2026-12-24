# AGENTS.md — trimphoto

A small single-window **GTK4 / libadwaita** image utility written in Rust. Open
an image from its first command-line argument, preview it full-window, and apply
**resize**, **rotate/flip** and **convert** operations from a left utility pane.
Every change is previewed in real time, entirely in RAM; nothing reaches disk
until the user saves.

## This project is spec-driven

`SPEC.md` is the **normative** statement of behaviour. Before changing code,
update `SPEC.md` and keep it in sync with what ships. Behaviour marked
**must** is a hard requirement; anything else is intended behaviour that should
not regress without discussion. Comments in the code cite SPEC sections. If a
piece of behaviour is not yet in the spec, add it there first.

`TODO.md` tracks outstanding work; work items are taken in order.

## Commands

- `cargo build` / `cargo build --release` — build.
- `cargo test` — unit + integration tests. These are **display-free**; they must
  never require an X display.
- `cargo clippy --bin trimphoto --lib -- -D warnings` — clippy must be
  silent to consider work done.
- `cargo fmt` — format before committing.
- `make srpm` / `make rpm` — Fedora packaging inputs (see Packaging below).
- One test: `cargo test <name-filter>`.

## Running the GUI for visual checks

Never drive the user's real display (`:0`). Use the nested display:

- `Xephyr -screen 1280x1024 :8` (started with `DISPLAY=:0` as its parent) gives
  a throwaway screen; run the app with `DISPLAY=:8 GDK_BACKEND=x11`.
- Find the window with `xwininfo -root -tree`, click with
  `xdotool mousemove --window <id> X Y click 1`, capture with
  `import -window <id>`.
- Stop test instances with `pkill -x trimphoto`.
- For a repeatable screenshot use `make screenshot` (`scripts/screenshot.sh`);
  it brings up and tears down a throwaway nested X server. The display
  bringup/teardown lore lives in `doc/Development.md`.  Use photo
  ~/Downloads/Cute_dog.jpg for the preview.

Visual checks are evidence; compiling and unit tests are **not** visible proof
of UI behaviour.

## Source layout

- `src/main.rs` — all UI: window, header, utility pane, the zoom/pan `ZoomView`,
  the off-thread preview pipeline (`PipelinePlan` / `perform_pipeline`), gating,
  the commit (write) path, and the error banner.
- `src/editing.rs` — the image algorithms (load/encode/decode, JPEG quality
  detection from DQT, PNG effort estimation, resize, rotate, flip). Deliberately
  **independent of GTK** so they can be unit-tested without a display.
- `src/lib.rs` — re-exports `editing` for tests and future reuse.

## Testing

- **Non-UI algorithms** live in `src/editing.rs` and are covered by unit tests
  (`cargo test --lib`). Keep them covered.
- **Common UI code paths** (selecting operations, saving, error cases such as
  saving to a read-only file) are covered by `tests/` integration tests that run
  under plain `cargo test` against the library-level pipeline, and by the
  headless a11y harness below for the real widgets.
- **Visual / accessibility e2e**: `scripts/gtk-e2e.sh` launches the real binary
  under Xvfb/Xephyr with a private D-Bus + AT-SPI stack and drives it through
  the accessibility tree (patterned after the nextcloud-album-sync harness).
  Screenshots are human evidence, not oracles.
- **The GUI e2e lane is `make test-gui`**: it first runs
  `scripts/check-gui-e2e-deps.sh` — which verifies the system packages the
  harness needs (Xvfb/Xephyr, at-spi2-core, python3-gobject, xdotool,
  ImageMagick, dbus) and prints the `dnf install` line for anything missing —
  then runs `scripts/gtk-e2e.sh`. Plain `cargo test` stays display-free; the
  display-driven suite opts in through this lane.

## README

`README.md` is the **user-facing** document and must keep this shape:

- Title, a short sales-pitch intro paragraph, and a glamour screenshot embedded
  from `doc/` (e.g. `doc/screenshot.png`).
- **Using TrimPhoto** with a subheading per feature (resize, rotate/flip,
  convert, save, zoom/pan, keyboard shortcuts).
- **Installation** with subheadings **Building a Fedora RPM** and **From source**
  (the latter documents `make install`, `PREFIX=`, `DESTDIR=`).

Keep the screenshot current with the shipped UI and keep the install/build
instructions in sync with the `Makefile` and `trimphoto.spec`. Developer-facing
detail lives in this AGENTS.md, not in the README.

## Packaging

Fedora packaging lives in `trimphoto.spec`, with `Jenkinsfile` (verbatim
`genericFedoraRPMPipeline()`) and a `Makefile` (`dist` / `srpm` / `rpm`). The
distro version is read from `trimphoto.spec`; keep it in sync with
`Cargo.toml`. Build and test a source RPM with:

```
make srpm
mock -r /etc/mock/fedora-44-x86_64.cfg --rebuild trimphoto-*.src.rpm
```

(no sudo required). The app links GTK4 / libadwaita dynamically, so the spec has
**no** static-link or size-budget checks (unlike qrsh).

## TODO.md

This file contains all the work items not yet tackled.  After completing
a work item from this file, the item should be removed from it.

## CHANGES.md

`CHANGES.md` is the change log: concise, newest first, a few literal
lines per entry (what changed, no marketing). Work in progress is
recorded under `## Unreleased` (near the top of the file); at release,
that section is renamed to `## <version> — <date>`.

Do not rewrite existing entries.

### Change tracking when making changes

Right before committing:

1. add a `CHANGES.md` entry under `## Unreleased`, explaining in a bullet
   point (preferably a single line) what the change was about.
2. Check no obsolete to-do items are in `TODO.md`, remove if they are.

## Release process

* Be sure you are in `master` branch and not in a worktree.
* Confirm that the `origin` remote `master` branch matches the local one.
* Bump spec version if the version in spec matches the latest `v<X>.<Y>.<Z>` tag.
  * Version numbers in code are formatted `<MAJOR>.<MINOR>.<MICRO>`.
  * Version numbers in tags are formatted `v<X>.<Y>.<Z>`.
* Match the versions in other files to that version (the Cargo files have a
  version too).
* Rename the `## Unreleased` section of `CHANGES.md` to `## <version> — <date>`.
* Check `README.md` is up to date: sections present, `doc/` screenshot current,
  and the install/build instructions match the `Makefile` and `trimphoto.spec`.
* Stop for user review.
* Commit, then tag (with a lightweight tag).
* Push `master` to `buildserver` (`git push buildserver master`) and push the
  tags to that remote too (`git push --tags buildserver`).
* Await for user to confirm that the builds in the build server are green.
* Push to `origin` — both the `master` branch and the tags.
