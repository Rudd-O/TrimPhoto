PROGNAME=trimphoto

# Cargo resolution: the caller may set CARGO_RUST; otherwise the user's own
# cargo (rustup-managed) when present, otherwise PATH (the Fedora mock jail
# provides PATH's cargo via the rust/cargo packages).
CARGO_RUST ?= $(shell test -x $(HOME)/.cargo/bin/cargo && echo $(HOME)/.cargo/bin/cargo || command -v cargo)
RUSTC_VER  ?= $(shell $(CARGO_RUST) --version 2>/dev/null | awk '{print $$2}')
XA := target/release/$(PROGNAME)

# Where `make install` puts things for source users (override with PREFIX/DESTDIR).
PREFIX ?= /usr/local
DESTDIR ?=
bindir := $(DESTDIR)$(PREFIX)/bin
datadir := $(DESTDIR)$(PREFIX)/share
libdir := $(DESTDIR)$(PREFIX)/lib

.PHONY: all clean build test clippy qa test-gui install uninstall screenshot dist rpm srpm

all: $(XA)

clean:
	find -name '*~' -print0 | xargs -0 rm -fv
	rm -fv *.tar.gz *.rpm

$(XA): src/*.rs Cargo.toml Cargo.lock
	$(CARGO_RUST) build --release
	@echo "build log: rustc $(RUSTC_VER) | x86_64 $$(stat -c%s $(XA)) B"

build: $(XA)

test: $(XA)
	$(CARGO_RUST) test --release

clippy: $(XA)
	$(CARGO_RUST) clippy --release

qa: build test clippy

# Headless GUI e2e lane: drives the real binary under a throwaway nested X
# server with a private D-Bus session and a hand-started AT-SPI stack
# (scripts/gtk-e2e.sh), covering operation selection, saving and the
# read-only-save error path through the accessibility tree. Plain `test`
# stays display-free; this lane opts in and first verifies its system
# dependencies (scripts/check-gui-e2e-deps.sh prints the dnf line for any
# missing package). See doc/Development.md for the lore.
test-gui:
	scripts/check-gui-e2e-deps.sh
	$(CARGO_RUST) build
	scripts/gtk-e2e.sh

dist: clean
	excludefrom= ; test -f .gitignore && excludefrom=--exclude-from=.gitignore ; DIR=$(PROGNAME)-`awk '/^Version:/ {print $$2}' $(PROGNAME).spec` && FILENAME=$$DIR.tar.gz && tar cvzf "$$FILENAME" --exclude="$$FILENAME" --exclude=.git --exclude=target --exclude=.gitignore $$excludefrom --transform="s|^|$$DIR/|S" --show-transformed *

rpm: dist
	T=`mktemp -d` && rpmbuild --define "_topdir $$T" -ta $(PROGNAME)-`awk '/^Version:/ {print $$2}' $(PROGNAME).spec`.tar.gz || { rm -rf "$$T"; exit 1; } && mv "$$T"/RPMS/*/* "$$T"/SRPMS/* . || { rm -rf "$$T"; exit 1; } && rm -rf "$$T"

srpm: dist
	T=`mktemp -d` && rpmbuild --define "_topdir $$T" -ts $(PROGNAME)-`awk '/^Version:/ {print $$2}' $(PROGNAME).spec`.tar.gz || { rm -rf "$$T"; exit 1; } && mv "$$T"/SRPMS/* . || { rm -rf "$$T"; exit 1; } && rm -rf "$$T"

# Source-user install: binary + desktop launcher + Nautilus context-menu
# extension. Mirrors what the RPM %install does, honouring PREFIX/DESTDIR.
install: $(XA)
	install -Dm755 $(XA) $(bindir)/$(PROGNAME)
	install -Dm644 com.rudd-o.TrimPhoto.desktop \
		$(datadir)/applications/com.rudd-o.TrimPhoto.desktop
	install -Dm644 nautilus/trimphoto.py \
		$(libdir)/nautilus-python/extensions/trimphoto.py
	@command -v update-desktop-database >/dev/null 2>&1 \
		&& update-desktop-database -q $(datadir)/applications || true

uninstall:
	rm -f $(bindir)/$(PROGNAME)
	rm -f $(datadir)/applications/com.rudd-o.TrimPhoto.desktop
	rm -f $(libdir)/nautilus-python/extensions/trimphoto.py
	@command -v update-desktop-database >/dev/null 2>&1 \
		&& update-desktop-database -q $(datadir)/applications || true

# Reproducible app screenshot: brings up a throwaway nested X server, shoots
# the window, tears it down. See doc/Development.md for the lore.  Per
# AGENTS.md the preview photo is the cute dog.
SHOT_IMAGE ?= $(HOME)/Downloads/Cute_dog.jpg
screenshot:
	$(CARGO_RUST) build
	TRIMPHOTO_SHOT_OPS=1 scripts/screenshot.sh doc/screenshot.png $(SHOT_IMAGE)
