<a name="blink-cargo-blink"></a>
<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" type="image/avif" srcset="docs/assets/blink-skim.avif">
    <img src="docs/assets/blink-skim.webp" width="100%" alt="Blink. Faster Rust rebuilds. A wind spirit in a long red scarf skims low over the sea to greet a butterfly.">
  </picture>
</p>

**Blink** (`cargo-blink`) is a Cargo subcommand for faster Rust rebuilds.
Give it a file you edited and it can narrow the check to the packages that use it.
If a build still feels slow, Blink can show you which steps held up the last crate.

[Install](#install-from-source) · [Focus a check](#focus-a-check) · [Read a build timeline](#see-where-build-time-goes)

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

## Focus a check

Imagine a workspace where `scene` draws a landscape using two libraries.
You edit `wind/src/lib.rs` to change how the grass moves.

<img src="docs/assets/focus.svg" width="100%" alt="The scene package depends on wind and paint. Only wind has changed.">

```sh
cargo blink focus wind/src/lib.rs
cargo blink focus wind/src/lib.rs --dependents
```

The first command selects `wind`. The second also selects `scene`, so you can
catch changes that break code using `wind`. Cargo can still check `paint` if
it needs that dependency to build `scene`.

Blink selects the packages. Cargo and rustc decide which work is still up to date.
If you point `focus` at the workspace’s root `Cargo.toml` or `Cargo.lock`, Blink checks
the whole workspace.

## See where build time goes

```sh
cargo blink dev --timings
cargo blink report target/cargo-timings/cargo-timing.html
```

Blink lists the longest compilation steps and traces back from the last one to
finish. At each step it shows which dependency supplied the last input it needed.
Here’s a sample timeline for the same three crates, with illustrative timings.

<img src="docs/assets/timings.svg" width="100%" alt="Illustrative build. Paint runs from 0 to 4 s and provides metadata at 1 s. Wind runs from 0 to 3 s and provides metadata at 2 s. Scene runs from 2 to 5 s.">

**What kept `scene` waiting?** In this example, `paint` takes four seconds to compile,
but its metadata is ready after just one. At two seconds, `wind` supplies the last
metadata `scene` needs. Cargo starts `scene` while both libraries are still compiling.
The illustrated build finishes at five seconds.

If you use a custom target directory, pass the HTML path Cargo prints. A fully
cached build may have no work to report.

## What Blink reuses

In a typical Rust workspace, Blink’s `dev`, `check` and `test` commands share an
incremental build profile. Clippy uses a separate target directory. Blink checks
the workspace, compiler flags and environment before reusing a saved Clippy target.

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
