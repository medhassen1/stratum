.PHONY: bench build release test lint fmt fmt-check doc check clean examples

build:
	cargo build

release:
	cargo build --release

test:
	cargo test --all-targets
	cargo test --doc

lint:
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

doc:
	cargo doc --no-deps --open

examples:
	cargo build --release --examples

check: fmt-check lint test

clean:
	cargo clean

bench:
	mkdir -p target/bench-data
	cargo run --release --example bench -- --dir target/bench-data
