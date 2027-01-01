# Blink (`cargo-blink`)

Fast native Rust edit builds, Clippy warm-target acceleration, and Cargo timing analysis.

> **Status:** `0.5.0-alpha.14` pre-release snapshot. Active correctness & speed work toward `0.5.0` is in progress (including closing `clippy::cargo_common_metadata` package-description and implicit-README cache-key parity).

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
