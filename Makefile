# Build and install PipeDuck. Packagers: `make DESTDIR=... PREFIX=/usr install`.
PREFIX  ?= /usr/local
DESTDIR ?=
CARGO   ?= cargo
BINDIR  ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share

.PHONY: all build test install uninstall

all: build

build:
	$(CARGO) build --release --locked

test:
	$(CARGO) test --workspace --locked

install: build
	install -Dm755 $${CARGO_TARGET_DIR:-target}/release/pipeduck $(DESTDIR)$(BINDIR)/pipeduck
	install -Dm644 assets/applications/pipeduck.desktop $(DESTDIR)$(DATADIR)/applications/io.github.errusso.PipeDuck.desktop
	for f in $$(cd assets/icons && find hicolor -type f); do \
		install -Dm644 assets/icons/$$f $(DESTDIR)$(DATADIR)/icons/$$f; \
	done
	install -Dm644 docs/pipeduck.1 $(DESTDIR)$(DATADIR)/man/man1/pipeduck.1
	install -Dm644 README.md $(DESTDIR)$(DATADIR)/doc/pipeduck/README.md
	install -Dm644 CHANGELOG.md $(DESTDIR)$(DATADIR)/doc/pipeduck/CHANGELOG.md

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/pipeduck $(DESTDIR)$(DATADIR)/applications/io.github.errusso.PipeDuck.desktop \
		$(DESTDIR)$(DATADIR)/man/man1/pipeduck.1
	rm -rf $(DESTDIR)$(DATADIR)/doc/pipeduck
	for f in $$(cd assets/icons && find hicolor -type f); do rm -f $(DESTDIR)$(DATADIR)/icons/$$f; done
