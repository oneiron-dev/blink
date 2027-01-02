<a name="blink-cargo-blink"></a>
<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" type="image/avif" srcset="docs/assets/blink-skim.avif">
    <img src="docs/assets/blink-skim.webp" width="100%" alt="Blink. Faster Rust rebuilds. A wind spirit in a long red scarf skims low over the sea to greet a butterfly.">
  </picture>
</p>

**Blink** finds the Rust packages you edited and asks Cargo to check them.

<a name="install-from-source"></a>
<a name="what-blink-does"></a>

## Try it in a Rust project

With Rust 1.85 or newer, run these commands from your project directory.

```sh
cargo install --git https://github.com/oneiron-dev/blink --locked
cargo blink check
```

After an edit, run **`cargo blink focus`** to check the packages with
uncommitted Git changes. Add `--dependents` to check their callers too.

In [Oneiron](https://github.com/oneiron-dev/oneiron), focusing on a calendar
edit took **75% less time** than checking the 186-package workspace.

<img src="docs/assets/oneiron-checks.svg" width="100%" alt="Median wall time in 12 warm trials on Oneiron. Cargo workspace check, 1,085 ms. Blink focus by file, 275 ms. Cargo by package name, 205 ms.">

Medians across 12 warm edits. Both shorter checks covered one package.
Naming it directly with `cargo check -p` was quickest here.
[Measurements and setup](docs/check-times.md)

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

<img src="docs/assets/check-paths.svg" width="100%" alt="After an edit to wind, a Cargo workspace check rechecks wind and scene and reuses paint. Blink focus rechecks only wind.">

**With plain Cargo**, `cargo check --workspace` rechecks `wind` and its caller,
`scene`. Cargo reuses the result for `paint` because it hasn’t changed.

**With Blink**, point `focus` at the file you’re editing.

```sh
cargo blink focus wind/src/lib.rs
```

Blink asks Cargo to check just `wind`. That gives you the same scope as
`cargo check -p wind` without looking up the package name. You decide when
to check `scene`.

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

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" type="image/avif" srcset="docs/assets/coast-sway.avif">
    <img src="docs/assets/coast-speed.svg" width="100%" alt="A butterfly hovers over the same coast in two winds. With wind(1) the grass sways gently. With wind(3) a stronger gust bends it far to the right.">
  </picture>
</p>

## See where build time goes

Which library held up `scene`? In this example build, Cargo starts `paint`
and `wind` together. The circles mark when each library has told Rust enough
about its types and functions for the app to use it.

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" type="image/svg+xml" srcset="docs/assets/build-clock.svg">
    <img src="docs/assets/build-lanes.svg" width="100%" alt="Illustrative build. Paint and wind start together. Paint provides metadata at 1 second and wind at 2. Scene starts at 2 while both libraries are still compiling, and finishes at 5.">
  </picture>
</p>

`paint` takes four seconds to compile but supplies its metadata after one.
**At two seconds, `wind` supplies the last input `scene` needs.** Cargo can
start compiling the app while both libraries are still building.

To inspect your own build, save Cargo’s timings and open them with Blink.

```sh
cargo blink dev --timings
cargo blink report target/cargo-timings/cargo-timing.html
```

Blink lists the slowest steps and traces the last dependency that let each
step start, working back from the final crate. If you use a custom target
directory, pass the HTML path Cargo prints. A fully cached build may have
no work to report.

## More commands

```sh
cargo blink dev               # Build without running
cargo blink test              # Run tests
cargo blink clippy --no-deps  # Lint your code
```

For a focused check outside Git, pass a file path to `cargo blink focus`.
Cargo still checks any dependencies it needs. Pointing `focus` at the workspace’s
root `Cargo.toml` or `Cargo.lock` selects the whole workspace.

Use `cargo blink --print dev` to preview the Cargo command or
`cargo blink --plan dev` for a machine-readable plan.
If you use rustup and Clippy is missing, run `rustup component add clippy`.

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
