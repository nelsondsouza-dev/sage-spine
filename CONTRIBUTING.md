# Contributing to sage-spine

Thank you for helping improve `sage-spine`!

## License & Attribution (Inbound = Outbound)

By submitting a pull request or patch, you agree that your contributions are licensed
under the project's **Apache License, Version 2.0** (`LICENSE`), preserving the attribution
requirements in `NOTICE` (Apache-2.0 Section 4(d) & Section 5).

## Before Opening a PR

- Discuss large architectural or wire-protocol changes in an issue first.
- Do **not** submit untested or unverified automated changes: every behavioral fix should
  include real tests exercising the actual code paths (no mock-only theater).
- Never add `unsafe` code (`unsafe_code = "forbid"`), `.unwrap()` calls in library/bin code
  (`unwrap_used = "deny"`), hardcoded local paths/hostnames, or secrets.

## Required Local Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```
