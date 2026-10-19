# Contributing

## Workflow

1. Run `make check` before every commit; it formats, lints with
   `-D warnings` and runs the full test suite.
2. Keep commits small and focused. A commit should do one thing its message
   can describe in a short imperative sentence.
3. New on-disk behaviour must come with a test that writes bytes to disk and
   reads them back, plus an update to `docs/FORMAT.md` if the layout changes.
   Crash and corruption behaviour belongs in `tests/crash.rs` and
   `tests/fuzz.rs`, which sweep every offset or mutate with a fixed seed.
4. Public items need rustdoc; CI builds the docs with warnings denied
   (`RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`).
5. Performance claims need a run of `make bench`; record the machine and
   whether the machine was otherwise idle in `docs/BENCHMARKS.md`.
6. Tests share the system temp directory: never assert on anything in it
   that you did not create yourself.

## Code conventions

- No `unsafe`; the crate forbids it at the root.
- Errors are `stratum::Error`. Use `Error::corruption` for anything that
  indicates damaged data and `Error::invalid` for caller mistakes.
- Keep modules bottom-up: lower layers must not import higher ones.
- Unit tests live next to the code; cross-module behaviour goes in `tests/`.

## Running the model test longer

`tests/model.rs` uses a seeded generator. To hunt for rare bugs, raise the
iteration counts locally or change the seed, and keep the failing seed in the
bug report.
