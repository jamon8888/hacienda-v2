#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

case "${1:-full}" in
  quick)
    cargo fmt --all -- --check
    cargo check --locked --workspace
    ;;
  full)
    cargo fmt --all -- --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    cargo test --locked --workspace
    ;;
  -h|--help)
    printf 'Usage: %s [quick|full]\n' "$0"
    printf 'quick: formatting and cargo check; full: formatting, Clippy, and tests\n'
    ;;
  *)
    printf 'Unknown mode: %s\n' "$1" >&2
    exit 2
    ;;
esac
