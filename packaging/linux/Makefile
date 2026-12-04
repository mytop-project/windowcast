PREFIX ?= /usr
DATADIR ?= $(PREFIX)/share
# The Mytop session launcher (mytop-session-common) looks for this file here.
SESSION_DATADIR ?= $(DATADIR)/mytop-session

.PHONY: install check
install:
	@case "$(SESSION_DATADIR)" in /*) ;; *) echo 'SESSION_DATADIR must be absolute.' >&2; exit 1;; esac
	install -d "$(DESTDIR)$(SESSION_DATADIR)"
	install -m 755 mytop-windowcast "$(DESTDIR)$(SESSION_DATADIR)/mytop-windowcast"

check:
	@/bin/sh -n mytop-windowcast || exit 1
