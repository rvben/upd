# The minimum supported Rust version, as a rustup toolchain name.
MSRV = $(shell sed -n 's/^rust-version = "\(.*\)"$$/\1/p' Cargo.toml)

.PHONY: build check-targets msrv test-tools rust-components target-toolchain release release-target test test-verbose lint lint-actions fmt fmt-check release-pins-check pre-push check ci clean run run-release install release-patch release-minor release-major

# Build debug binary
build:
	cargo build --locked

# Compile every target, tests included, for TARGET (default: the host)
check-targets:
	cargo check --locked --all-targets $(if $(TARGET),--target $(TARGET))

# Check that the crate builds on the declared minimum supported Rust version,
# installing that toolchain first (the runner's rustup has only the pinned one).
msrv:
	rustup toolchain install $(MSRV) --profile minimal
	cargo +$(MSRV) check --locked --all-targets

# Install the tools the test suite needs beyond Rust; some integration tests
# run uv. Every workflow that runs the suite runs this target, so none can
# test with fewer tools than CI. Jobs without mise rely on the runner's Rust
# and install the uv version pinned in .mise.toml with pipx.
UV_VERSION := $(shell sed -n 's/^uv = "\(.*\)"$$/\1/p' .mise.toml)

test-tools:
	if command -v mise >/dev/null 2>&1; then \
		mise install rust uv; \
	else \
		pipx install --force "uv==$(UV_VERSION)"; \
	fi

# Build release binary
release:
	cargo build --release --locked

# Build the release binary for TARGET.
release-target:
	@test -n "$(TARGET)" || { echo "usage: make release-target TARGET=<triple>" >&2; exit 2; }
	cargo build --release --locked --target $(TARGET)

.PHONY: macos-release-binary
# Maturin packages the native CLI. Reuse those bytes for the standalone archive.
macos-release-binary:
	python3 scripts/macos-release-binary.py "$(TARGET)" "$(RELEASE_TAG)"

# Add the formatter and linter to the active toolchain.
rust-components:
	rustup component add rustfmt clippy

# Install the mise-pinned Rust and the standard library for TARGET.
target-toolchain:
	@test -n "$(TARGET)" || { echo "usage: make target-toolchain TARGET=<triple>" >&2; exit 2; }
	mise install rust
	rustup target add $(TARGET)

# Run all tests
# Several registry tests intentionally exercise process-global credential and
# index environment variables, so they must not race each other.
test:
	cargo test --locked -- --test-threads=1

# Run tests with output
test-verbose:
	cargo test --locked -- --nocapture --test-threads=1

# Lint the GitHub Actions workflows at medium severity and above
lint-actions:
	uvx zizmor@1.33.1 --min-severity=medium .github/workflows/

# Run clippy lints
lint:
	cargo clippy --locked --all-targets -- -D warnings

# Format code
fmt:
	cargo fmt

# Check formatting without changing files
fmt-check:
	cargo fmt -- --check

# Verify that every distributed integration uses the canonical release pins.
release-pins-check:
	python3 scripts/sync-release-pins.py --check
	python3 -m unittest discover -s scripts/tests -p 'test_*.py'

# The quick checks: what the pre-push hook and Vership run locally. The test
# suite runs in CI.
pre-push: release-pins-check fmt-check lint

# Everything CI's test job runs, in the order it runs them. CI invokes this
# target rather than repeating the list, so the two cannot drift apart.
ci: pre-push test

# Alias for `ci`
check: ci

# Clean build artifacts
clean:
	cargo clean

# Run debug build
run:
	cargo run --locked

# Run with arguments
run-release:
	./target/release/upd

# Install to ~/.cargo/bin
install:
	cargo install --locked --path .

release-patch:
	vership bump patch

release-minor:
	vership bump minor

release-major:
	vership bump major
