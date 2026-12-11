# Builds, checks, and packages the plugin. What it needs to know comes from
# Cargo.toml (the program's name) and plugin.json (the plugin's id).
#
#   make test      run the tests
#   make lint      rustfmt and clippy, as CI runs them
#   make plugin    the installable plugin folder, dist/plugins/<id>/
#   make package   that folder as the registry's archive, dist/archives/<id>/<target>.zip
#   make install   copy the plugin folder into your Celesta user plugin folder
#   make clean     remove target/ and dist/
#
# TARGET=<rust target triple> builds for another target than this computer's.
# LOCKED=--locked refuses to change Cargo.lock, as CI does.

CARGO ?= cargo
TARGET ?=
LOCKED ?=

PACKAGE := $(shell sed -n 's/^name = "\(.*\)"$$/\1/p' Cargo.toml | head -n 1)
ID := $(shell sed -n 's/^  "id": "\(.*\)",$$/\1/p' plugin.json | head -n 1)

# The target as plugin.json's `executable` names it: `<os>-<arch>`, in Rust's
# names (macos-aarch64, linux-x86_64, windows-x86_64, ...).
RUSTC_CFG := $(shell rustc --print cfg $(if $(TARGET),--target $(TARGET)))
OS := $(patsubst target_os="%",%,$(filter target_os=%,$(RUSTC_CFG)))
ARCH := $(patsubst target_arch="%",%,$(filter target_arch=%,$(RUSTC_CFG)))
PLATFORM := $(OS)-$(ARCH)
EXE := $(if $(filter windows,$(OS)),.exe,)

TARGET_FLAG := $(if $(TARGET),--target $(TARGET))
BUILT := target/$(if $(TARGET),$(TARGET)/)release/$(PACKAGE)$(EXE)
PROGRAM := bin/$(PLATFORM)/$(PACKAGE)$(EXE)
PLUGIN_DIR := dist/plugins/$(ID)
ARCHIVE := dist/archives/$(ID)/$(PLATFORM).zip

.PHONY: all build test lint plugin package install clean

all: test

build:
	$(CARGO) build --release $(LOCKED) $(TARGET_FLAG)

test:
	$(CARGO) test $(LOCKED) $(TARGET_FLAG)

lint:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets $(LOCKED) $(TARGET_FLAG) -- -D warnings

# plugin.json is the manifest as it is; it must name this program for this
# platform.
plugin: build
	@grep -q '"$(PLATFORM)": "$(PROGRAM)"' plugin.json || { \
	  echo 'plugin.json names no "$(PLATFORM)": "$(PROGRAM)" in its executable' >&2; exit 1; }
	rm -rf "$(PLUGIN_DIR)"
	mkdir -p "$(PLUGIN_DIR)/bin/$(PLATFORM)" "$(PLUGIN_DIR)/licenses"
	cp plugin.json "$(PLUGIN_DIR)/celesta-plugin.json"
	cp "$(BUILT)" "$(PLUGIN_DIR)/$(PROGRAM)"
	cp LICENSE-MIT LICENSE-APACHE "$(PLUGIN_DIR)/licenses/"
	@echo "Plugin folder: $(PLUGIN_DIR)"

# The registry's layout: the plugin folder's contents at the archive's root,
# in the folder layout celesta-studio/publish-plugin-action takes.
package: plugin
	rm -f "$(ARCHIVE)"
	mkdir -p "$(dir $(ARCHIVE))"
	@if command -v zip >/dev/null 2>&1; then \
	  (cd "$(PLUGIN_DIR)" && zip -q -X -r "$(CURDIR)/$(ARCHIVE)" .); \
	elif command -v 7z >/dev/null 2>&1; then \
	  (cd "$(PLUGIN_DIR)" && 7z a -tzip -bd "$(CURDIR)/$(ARCHIVE)" . >/dev/null); \
	else \
	  echo "make package needs zip or 7z" >&2; exit 1; \
	fi
	@echo "Archive: $(ARCHIVE)"

# Celesta's user plugin folder on each system; Celesta asks before it runs a
# plugin found there for the first time.
install: plugin
	@case "$(OS)" in \
	  macos) folder="$$HOME/Library/Application Support/Celesta/plugins";; \
	  windows) folder="$$APPDATA/Celesta/plugins";; \
	  *) folder="$${XDG_DATA_HOME:-$$HOME/.local/share}/celesta/plugins";; \
	esac; \
	mkdir -p "$$folder" && rm -rf "$$folder/$(ID)" && cp -R "$(PLUGIN_DIR)" "$$folder/" && \
	echo "Installed $(ID) in $$folder: reload plugins in Celesta and allow it"

clean:
	$(CARGO) clean
	rm -rf dist
