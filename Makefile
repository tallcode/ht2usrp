TARGET_DIR ?= target

.PHONY: build fmt lint test check deb
build:
	cargo build --release --locked --target-dir "$(TARGET_DIR)"

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets --all-features -- -D warnings

test:
	cargo test --locked --all-features

check: lint test

deb:
	./scripts/build-deb.sh
