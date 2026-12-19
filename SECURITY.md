# Security policy

## Reporting vulnerabilities

Do not open public issues. Submit disclosures privately via GitHub Private Vulnerability Reporting by opening a draft advisory at `https://github.com/nelsondsouza-dev/sage-spine/security/advisories/new`.

Include reproduction steps, affected versions or commit SHAs, and security impact so we can respond within 72 hours. Only `main` and the latest tagged release receive security patches.

## Hardening boundaries

- SQLite WAL persistence with atomic crash-safe alert outbox transitions, bounded 5-second HTTP delivery timeouts, and delivery-error token redaction.
- Compile-time guarantees enforcing `#![forbid(unsafe_code)]` and `#![deny(clippy::unwrap_used)]`, plus strict numeric validation rejecting negative and non-finite ledger costs.
