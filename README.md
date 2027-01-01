# Blink (`cargo-blink`)

Fast native Rust edit builds, Clippy warm-target acceleration, and Cargo timing analysis.

> **Status:** `0.5.0-alpha.15` pre-release snapshot. A Clippy selection is now keyed on each workspace member's complete manifest, implicit README presence, member order, `Cargo.lock` and the manifests of local path dependencies; in our Cargo 1.96.1 regression probes `clippy::cargo_common_metadata` agrees with a fresh target. Workspace shapes that cannot be reproduced exactly (character-class or leading-dot member globs, uncertain links) are refused instead of reused. Correctness and speed work toward `0.5.0` continues.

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
