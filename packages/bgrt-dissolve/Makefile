CC       ?= cc
PKG_CONFIG ?= pkg-config

CFLAGS   ?= -O2
WARNFLAGS = -std=c11 -Wall -Wextra -Wpedantic -Wshadow -Wformat=2
DRM_CFLAGS := $(shell $(PKG_CONFIG) --cflags libdrm)
DRM_LIBS   := $(shell $(PKG_CONFIG) --libs libdrm)

PREFIX   ?= /usr/local
BINDIR   ?= $(PREFIX)/bin

all: bgrt-dissolve

bgrt-dissolve: bgrt-dissolve.c
	$(CC) $(CFLAGS) $(WARNFLAGS) $(CPPFLAGS) $(DRM_CFLAGS) -o $@ $< $(LDFLAGS) $(DRM_LIBS) -lm

install: bgrt-dissolve
	install -Dm755 bgrt-dissolve "$(DESTDIR)$(BINDIR)/bgrt-dissolve"

clean:
	rm -f bgrt-dissolve

.PHONY: all install clean
