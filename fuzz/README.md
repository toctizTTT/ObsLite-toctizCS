# Fuzzing

`repair` feeds arbitrary files to the start-up repair of recordings cut short (`src/mp4.rs`), which
SECURITY.md lists in scope: it must return an error for a damaged file, never panic, hang or run
out of memory. The `seeds/repair` files are a fragmented recording, the same one cut short and
the same one made regular, from the unit tests.

It needs a nightly toolchain and cargo-fuzz:

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
mkdir -p fuzz/corpus/repair
cargo +nightly fuzz run repair fuzz/corpus/repair fuzz/seeds/repair -- -max_total_time=300
```

A failing input is saved in `fuzz/artifacts/repair/`; `cargo +nightly fuzz run repair <file>`
runs it again. CI runs this for two minutes on pull requests that change `src/mp4.rs` or `fuzz/`
and for twenty minutes once a week (`.github/workflows/fuzz.yml`).
