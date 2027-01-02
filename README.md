<a name="blink-cargo-blink"></a>
<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" type="image/avif" srcset="docs/assets/blink-skim.avif">
    <img src="docs/assets/blink-skim.webp" width="100%" alt="Blink. Faster Rust rebuilds. A wind spirit in a long red scarf skims low over the sea to greet a butterfly.">
  </picture>
</p>

**Blink** (`cargo-blink`) is a subcommand for Cargo, Rust’s build tool.
Point it at a file you edited to check just its package. Blink can also tune
development builds and show you which steps held up a slow build.

[Install](#install-from-source) · [Try it](#try-it-in-a-rust-project) · [Find slow build steps](#see-where-build-time-goes)

## Make the grass bend

Imagine you’re building the coast in the banner as a Rust app. Gustling races
past the butterfly, but the grass barely moves.

<img src="docs/assets/coast-workspace.svg" width="100%" alt="Three packages share a workspace. Gustling represents wind, which sets the angle. The easel represents scene, the app that calls both libraries. The palette represents paint, which draws the grass.">

The app, `scene`, asks `wind` how far the grass should bend. It passes that
angle to `paint`, which draws each blade. All three packages share a workspace.

<a name="focus-a-check"></a>

## Plain Cargo vs. Blink

You’ve already checked the workspace. You edit `wind/src/lib.rs` so `wind()`
returns a bigger angle. What gets checked again?

<img src="docs/assets/cargo-vs-blink.svg" width="100%" alt="After an edit to wind, a Cargo workspace check rechecks wind and scene and reuses paint. Blink focus rechecks only wind.">

**With plain Cargo**, `cargo check --workspace` rechecks `wind` and its caller,
`scene`. Cargo reuses the result for `paint` because it hasn’t changed.

**With Blink**, pass the file you’re editing to `focus`.

```sh
cargo blink focus wind/src/lib.rs
```

Blink finds the package that owns the file and asks Cargo to check just
`wind`. You get the same scope as `cargo check -p wind` without looking up
the package name.

## Let the app set the speed

Now you want both a breeze and a gust. You change `wind()` to take a speed.
The library passes its focused check, but `scene` still calls `wind()` with
no argument. Add `--dependents` to check the caller too.

```sh
cargo blink focus \
  wind/src/lib.rs --dependents
```

This time Rust points to the missing argument in `scene/src/main.rs`.
Pass in the speed and run the same check again.

```diff
-let angle = wind();
+let angle = wind(3);
```

The check passes. When you run the app, one number now controls how far
the grass bends.

<img src="docs/assets/coast-speed.svg" width="100%" alt="The same butterfly hovers over two views of the coast. With wind(1) the grass stands nearly upright. With wind(3) the gust bends it far to the right.">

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

For a focused check, replace `wind/src/lib.rs` with a file in your project.
Cargo still checks any dependencies it needs. Pointing `focus` at the workspace’s
root `Cargo.toml` or `Cargo.lock` selects the whole workspace.

Use `cargo blink --print dev` to see the Cargo command before you build.
For a machine-readable plan, run `cargo blink --plan dev`.

## See where build time goes

```sh
cargo blink dev --timings
cargo blink report target/cargo-timings/cargo-timing.html
```

The first command builds your project and saves Cargo’s timing report.
The second lists the slowest steps and works backward from the last crate
to finish. If `scene` finished last, Blink shows whether it was waiting for
`wind` or `paint` before it could start.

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
