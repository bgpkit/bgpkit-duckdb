# Build and test targets for the bgpkit DuckDB extension.
#
# Every target here is verified against DuckDB v2.0.1 on linux_amd64. The
# extension binary is version- and platform-locked, so both values are read
# from the CLI that will load it rather than hardcoded.

PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))
DUCKDB := $(PROJ_DIR).tools/duckdb
EXTENSION := bgpkit
# Read from the CLI that will load the extension. The binary is version locked, so
# a hardcoded value here would be a second place to forget on every DuckDB upgrade.
TARGET_DUCKDB_VERSION := $(shell $(DUCKDB) --version 2>/dev/null | awk '{print $$1}')
BUILD_DIR := $(PROJ_DIR)build
METADATA := $(PROJ_DIR)scripts/append_extension_metadata.py
EXTENSION_VERSION := $(shell sed -n 's/^version = "\(.*\)"$$/\1/p' $(PROJ_DIR)Cargo.toml)
# cdylib suffix differs by platform: .so on Linux, .dylib on macOS, .dll on Windows.
UNAME_S := $(shell uname -s)
ifeq ($(UNAME_S),Darwin)
LIB_SUFFIX := dylib
else
LIB_SUFFIX := so
endif
LIB = $(PROJ_DIR)target/$(1)/libbgpkit_duckdb.$(LIB_SUFFIX)

.PHONY: all debug release fmt clippy check test test-release sql check-tools

all: debug

check-tools:
	@test -x "$(DUCKDB)" || { \
		echo "missing DuckDB CLI at $(DUCKDB)" >&2; \
		echo "DuckDB 2.0.1 must load this extension; see README, Build" >&2; \
		exit 1; \
	}

# Append the C_STRUCT_UNSTABLE metadata footer that LOAD requires.
define metadata
	mkdir -p $(BUILD_DIR)/$(1)
	python3 $(METADATA) -l $(call LIB,$(1)) -n $(EXTENSION) \
		-o $(BUILD_DIR)/$(1)/$(EXTENSION).duckdb_extension \
		--abi-type C_STRUCT_UNSTABLE \
		-dv $(TARGET_DUCKDB_VERSION) \
		--duckdb-platform "$$($(DUCKDB) -no-agent -noheader -list -c 'PRAGMA platform')" \
		--extension-version $(EXTENSION_VERSION)
endef

debug: check-tools
	cargo build -p bgpkit-duckdb
	$(call metadata,debug)

release: check-tools
	cargo build --release -p bgpkit-duckdb
	$(call metadata,release)

fmt:
	cargo fmt --all

clippy:
	cargo clippy --all-targets --all-features -- -D warnings

check:
	cargo fmt --all --check
	cargo clippy --all-targets --all-features -- -D warnings

test: debug
	cargo test --workspace
	$(PROJ_DIR)scripts/e2e.sh debug
	$(PROJ_DIR)scripts/e2e-search.sh debug

test-release: release
	cargo test --workspace --release
	$(PROJ_DIR)scripts/e2e.sh release
	$(PROJ_DIR)scripts/e2e-search.sh release

sql: debug
	cd $(PROJ_DIR) && $(DUCKDB) -no-agent -unsigned -f test/sql/bgpkit.sql
