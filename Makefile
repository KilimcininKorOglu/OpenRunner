# Local runs prefix cargo with cargo-gc, which removes stale build artifacts.
# CI runs set CARGO=cargo, because each CI run starts with an empty target directory.
CARGO ?= cargo gc
MUSL_TARGETS := x86_64-unknown-linux-musl aarch64-unknown-linux-musl
# Lazy, so only the icu recipe runs rustc.
HOST_TARGET = $(shell rustc -vV | sed -n 's/^host: //p')
LIZARD_EXCLUDE := --exclude 'tools/capture/.venv/*'

.PHONY: icu build test fmt-check clippy lint complexity capture-check musl check

# openrunner-icu links static ICU archives; the script skips a current build.
icu:
	tools/icu/build.sh $(HOST_TARGET)

build: icu
	$(CARGO) build --workspace --all-targets

test: icu
	$(CARGO) test --workspace --all-targets

fmt-check:
	cargo fmt --all --check

clippy: icu
	$(CARGO) clippy --workspace --all-targets -- -D warnings

lint: fmt-check clippy

complexity:
	lizard -C 10 -w -l rust -l python $(LIZARD_EXCLUDE) crates tools/capture

capture-check:
	cd tools/capture && uv run ruff format --check . && uv run ruff check . && uv run python -m unittest discover -s tests -t .
	pyright

musl:
	for target in $(MUSL_TARGETS); do tools/icu/build.sh $$target && $(CARGO) zigbuild --release --target $$target || exit 1; done

check: lint test complexity capture-check
