#!/usr/bin/env bash
set -euo pipefail

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  echo "Usage: $0 <version> [--push]" >&2
  exit 1
fi

VERSION="$1"
PUSH=0
if [ "${2:-}" = "--push" ]; then
  PUSH=1
elif [ -n "${2:-}" ]; then
  echo "Unknown flag: $2" >&2
  exit 1
fi

if ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Error: version must be strict SemVer X.Y.Z (got '$VERSION')" >&2
  exit 1
fi

TAG="v${VERSION}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

if [ -n "$(git status --porcelain)" ]; then
  echo "Error: working tree is not clean" >&2
  exit 1
fi

BRANCH="$(git branch --show-current)"
if [ "$BRANCH" != "main" ]; then
  echo "Error: releases must be tagged from main (current branch: '$BRANCH')" >&2
  exit 1
fi

if git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null 2>&1; then
  echo "Error: tag ${TAG} already exists" >&2
  exit 1
fi

python3 - "$VERSION" <<'PY'
import sys, tomllib
want = sys.argv[1]
with open("Cargo.toml", "rb") as f:
    data = tomllib.load(f)
got = data.get("package", {}).get("version") or data.get("workspace", {}).get("package", {}).get("version")
if got != want:
    raise SystemExit(f"Error: Cargo.toml version '{got}' does not match '{want}'")
PY

if ! grep -q "^## \[${VERSION}\]" CHANGELOG.md; then
  echo "Error: CHANGELOG.md is missing a '## [${VERSION}]' section" >&2
  exit 1
fi

echo "==> Running local CI"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}" ./scripts/ci.sh

echo "==> Creating annotated tag ${TAG}"
git tag -a "${TAG}" -m "${TAG}"

if [ "$PUSH" -eq 1 ]; then
  echo "==> Pushing main and ${TAG}"
  git push origin main
  git push origin "${TAG}"
else
  echo "Tag ${TAG} created locally. Push to trigger the release workflow:"
  echo "  git push origin main"
  echo "  git push origin ${TAG}"
fi
