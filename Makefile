# Local runs prefix cargo with cargo-gc, which removes stale build artifacts.
# CI runs set CARGO=cargo, because each CI run starts with an empty target directory.
CARGO ?= cargo gc
MUSL_TARGETS := x86_64-unknown-linux-musl aarch64-unknown-linux-musl
LIZARD_EXCLUDE := --exclude 'tools/capture/.venv/*'

.PHONY: build test fmt-check clippy lint complexity capture-check musl check

build:
	$(CARGO) build --workspace --all-targets

test:
	$(CARGO) test --workspace --all-targets

fmt-check:
	cargo fmt --all --check

clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

lint: fmt-check clippy

complexity:
	lizard -C 10 -w -l rust -l python $(LIZARD_EXCLUDE) crates tools/capture

capture-check:
	cd tools/capture && uv run ruff format --check . && uv run ruff check . && uv run python -m unittest discover -s tests -t .
	pyright

musl:
	for target in $(MUSL_TARGETS); do $(CARGO) zigbuild --release --target $$target || exit 1; done

check: lint test complexity capture-check
