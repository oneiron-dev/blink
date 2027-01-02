# Checking one calendar edit in Oneiron

We changed a string in [forms-calendar](https://github.com/oneiron-dev/oneiron/blob/29149912ffc9fc3322c223a062721ac4c49d8f50/packs/forms-calendar/src/lib.rs#L18) in Oneiron’s 186-package workspace. We timed three ways of checking that edit.

| Command | What it selected | Median elapsed time |
| --- | --- | ---: |
| `cargo check --workspace` | All workspace members | 1,085 ms |
| `cargo blink focus packs/forms-calendar/src/lib.rs` | One package, found by file | 275 ms |
| `cargo check -p forms-calendar` | One package, named directly | 205 ms |

The workspace check reused most of its previous work. Cargo rechecked
`forms-calendar`, `pack-booking`, `pack-calendar`, `pack-crm` and
`pack-meetings`, and compiled `host-home`. The other two commands checked
only `forms-calendar`.

Blink focus took 74.7% less time than the workspace check on this edit.
The two commands cover different code and use different development profiles.
If you know which package owns a file, naming it directly was the quickest
way to check it here. Neither single-package check catches errors in callers.

## How we measured

- [Oneiron revision 2914991](https://github.com/oneiron-dev/oneiron/tree/29149912ffc9fc3322c223a062721ac4c49d8f50), Rust 1.96.1, Apple M4 Max with 16 CPU cores, macOS 27.2.1.
- [Blink 0.5.0](https://github.com/oneiron-dev/blink/tree/9054dc583491e49314677ac9232934b6c00c9771) built in release mode with Rust 1.98.1. Each command used its default profile. The two plain Cargo commands used separate target directories. Blink used its own profile directory.
- With dependencies cached and Cargo offline, run all three commands once. Change the string literal `"calendar.event"` to `"calendar.event00"` and run all three again. Exclude both warmup rounds.
- For each of 12 trials, change the suffix once, from `01` through `12`. Time all three commands against that same edit, one at a time, from process launch to exit. Use each of the six possible command orders twice.
- Confirm success and a fresh check of `forms-calendar` in every run. Take the median for each command and compute the percentage reduction from the unrounded medians.

[Raw times and command order](check-times.csv) · [Back to the quick start](../README.md#try-it-in-a-rust-project)
