# Blink (`cargo-blink`)

Fast native Rust edit builds, Clippy warm-target acceleration, and Cargo timing analysis.

> **Status:** `0.5.0` release. Clippy selections key every workspace member's complete manifest, implicit README discovery, member order, `Cargo.lock`, and local path dependency manifests so `clippy::cargo_common_metadata` matches fresh Cargo, while refusing workspace shapes that cannot be verified exactly (character-class or leading-dot member globs, uncertain symlinks). Linux warm-target restore, check-to-Clippy priming, closed-workspace metadata queries, and multi-threaded native SHA-256 inventory verification run under the effective job grant with bit-for-bit receipt parity.

## Install from source

```bash
cargo install --path . --locked
```

Requires Rust `1.85+` (Edition 2024).

## What Blink does

- **Fast edit/check/test loops (`dev`, `check`, `test`, `clippy`)**: reuses warm target artifacts safely with strict policy, flag, environment, and target-boundary fingerprinting plus jobserver-aware scheduling.
- **Clippy policy discovery**: tracks Cargo-supplied lint configuration, workspace membership, MSRV, features, compiler switches, profiles, and declared wrappers before restoring warm targets.
- **Timing & bottleneck analysis**: measures compile, link, and lint phases so large Rust workspaces cut wall time without giving up diagnostic parity against fresh Cargo.

## Run tests

```bash
cargo test --locked
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Third-party dependency notices are in [`third-party/`](third-party/).
