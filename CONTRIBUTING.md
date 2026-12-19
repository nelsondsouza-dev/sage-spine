# Contributing to sage-spine

Patches and bug fixes for this repository are welcome from external contributors.

## Review workflow

Every commit targeting `main` must arrive through a pull request reviewed by `@nelsondsouza-dev`, as configured in [CODEOWNERS](.github/CODEOWNERS). Open an issue first before proposing schema or state-machine changes.

## Local verification

GitHub Actions is intentionally disabled in this repository to avoid cloud CI costs. Run the local CI script before opening a pull request:

```sh
./scripts/ci.sh
```

Running that script checks formatting (`cargo fmt --all --check`), enforces Clippy (`cargo clippy --all-targets -- -D warnings`), and executes the test suite single-threaded (`CARGO_BUILD_JOBS=1 cargo test -- --test-threads=1`).

All Rust code must preserve `#![forbid(unsafe_code)]`, avoid `.unwrap()` calls in library and binary targets, and include real tests exercising SQLite stores and HTTP delivery.

## Inbound and outbound licensing

Submitting a contribution means you license your work under the [Apache License, Version 2.0](LICENSE) and preserve the attribution notice in [NOTICE](NOTICE) per Apache-2.0 Section 4(d) and Section 5.
