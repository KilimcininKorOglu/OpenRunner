# Local runs prefix cargo with cargo-gc, which removes stale build artifacts.
# CI runs set CARGO=cargo, because each CI run starts with an empty target directory.
CARGO ?= cargo gc
MUSL_TARGETS := x86_64-unknown-linux-musl aarch64-unknown-linux-musl
# Lazy, so only the icu recipe runs rustc.
HOST_TARGET = $(shell rustc -vV | sed -n 's/^host: //p')
LIZARD_EXCLUDE := --exclude 'tools/capture/.venv/*'
# The python of the ziglang package with the zig that tools/icu/build.sh pins
# (zig_pin), installed with `uv tool install ziglang==<zig_pin>`. Both the ICU
# build and cargo-zigbuild, which tries `python -m ziglang` before `zig`, use it.
ZIG_PYTHON ?= $(shell uv tool dir)/ziglang/bin/python

IMAGES ?= go rust node python php java dotnet swift full
# A published package that the job images take their unchanged layers from.
IMAGE_PACKAGE ?=

.PHONY: icu build test web-test fmt-check clippy lint complexity capture-check musl images packages check

# openrunner-icu links static ICU archives; the script skips a current build.
icu:
	tools/icu/build.sh $(HOST_TARGET)

build: icu
	$(CARGO) build --workspace --all-targets

test: icu
	$(CARGO) test --workspace --all-targets

# The scripts of the web interface and of the agent plugin; needs Node.js 22.7 or
# later and no package.
web-test:
	node --test crates/openrunner/web/tests/page.test.js tools/plugin/opencode.test.js

fmt-check:
	cargo fmt --all --check

clippy: icu
	$(CARGO) clippy --workspace --all-targets -- -D warnings

lint: fmt-check clippy

complexity:
	lizard -C 10 -w -l rust -l python -l javascript $(LIZARD_EXCLUDE) crates plugins tools/capture tools/plugin

capture-check:
	cd tools/capture && uv run ruff format --check . && uv run ruff check . && uv run python -m unittest discover -s tests -t .
	pyright

musl:
	for target in $(MUSL_TARGETS); do ZIG="$(ZIG_PYTHON) -m ziglang" tools/icu/build.sh $$target && CARGO_ZIGBUILD_PYTHON_PATH="$(ZIG_PYTHON)" $(CARGO) zigbuild --release --target $$target || exit 1; done

# Builds and checks the job images for the architecture of this machine.
images:
	for name in $(IMAGES); do images/build.sh $$name $(IMAGE_PACKAGE) && images/test.sh $$name openrunner-job:$$name || exit 1; done

# Builds the .deb and .rpm packages from the binaries of `make musl` into
# target/packages and installs those of this machine in containers.
packages: VERSION = $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
packages:
	deploy/package/build.sh $(VERSION) x64 target/x86_64-unknown-linux-musl/release/openrunner target/packages
	deploy/package/build.sh $(VERSION) arm64 target/aarch64-unknown-linux-musl/release/openrunner target/packages
	deploy/package/test.sh $(VERSION) target/packages

check: lint test web-test complexity capture-check
