<a name="blink-cargo-blink"></a>
<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" srcset="docs/assets/blink.svg">
    <img src="docs/assets/blink.webp" width="100%" alt="Blink. Faster Rust rebuilds. A wind spirit in a red scarf skims across the sea and stops to greet a butterfly.">
  </picture>
</p>

**Blink** (`cargo-blink`) is a Cargo subcommand for faster Rust rebuilds. It reuses
compatible build artifacts between edits and shows which crates take the longest to compile.

## Install from source

You’ll need Rust 1.85 or newer.

```sh
git clone https://github.com/oneiron-dev/blink.git
cargo install --path ./blink --locked
```

<a name="what-blink-does"></a>

## Try it in a Rust project

From your crate or workspace, use `check` to type-check an edit and `dev` to build
without running. Use `test` to run tests or `clippy --no-deps` to lint your code.

```sh
cargo blink check
cargo blink dev
cargo blink test
cargo blink clippy --no-deps
```

If you use rustup and Clippy is missing, run `rustup component add clippy`.

Use `cargo blink --print dev` to see the Cargo command before you build.
For a machine-readable plan, run `cargo blink --plan dev`.

## See where build time goes

```sh
cargo blink dev --timings
cargo blink report target/cargo-timings/cargo-timing.html
```

The report lists the longest compilation steps and the chain of dependencies
that finished last. If you use a custom target directory, pass the HTML path
Cargo prints. A fully cached build may have no work to report.

## What Blink reuses

Blink checks build flags, environment settings and target paths before it reuses
artifacts. Clippy has a separate target directory so lint runs can reuse previous
work without disturbing your development build.

<details>
<summary>What changed in 0.5.0</summary>

Blink checks each workspace member’s full manifest, implicit README discovery,
member order, `Cargo.lock` and local dependency manifests when selecting a Clippy
target. This keeps `clippy::cargo_common_metadata` consistent with a fresh Cargo run.
Blink declines reuse for workspace layouts it can’t verify, including certain
member globs and ambiguous symlinks.

On Linux, Blink respects the available job budget when it restores build
artifacts, primes Clippy from a check, queries workspace metadata and verifies
the artifact inventory in parallel. The verification receipts remain identical.

</details>

## Run tests

From the Blink repository, run `cargo test --locked`.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Third-party dependency notices are in [`third-party/`](third-party/).
