.PHONY: build test lint fmt check clean

build:
	cargo build

test:
	cargo test

lint:
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt --all

check: fmt lint test

clean:
	cargo clean
