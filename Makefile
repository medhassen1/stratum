.PHONY: bench build release test lint fmt fmt-check doc doc-check check clean examples docker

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

doc-check:
	RUSTDOCFLAGS="-D warnings" cargo doc --no-deps

docker:
	docker build -t stratum .

examples:
	cargo build --release --examples

check: fmt-check lint test doc-check

clean:
	cargo clean

bench:
	mkdir -p target/bench-data
	cargo run --release --example bench -- --dir target/bench-data
