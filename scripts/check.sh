#!/usr/bin/env bash
# The local gate: formatting, lints, tests, and freshness of generated code. Stops at the first
# failure. Runs from any directory.
set -euo pipefail

CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

# A Homebrew cargo ignores rust-toolchain.toml, so prefer the one managed by rustup.
if [[ -d "${HOME:-}/.cargo/bin" ]]; then
  export PATH="$HOME/.cargo/bin:$PATH"
fi

step() {
  printf '\n==> %s\n' "$*"
  "$@"
}

step cargo fmt --all --check # Resolves no dependencies, so it has no --locked option.
step cargo clippy --workspace --all-targets --locked -- -D warnings
step cargo test --workspace --locked
step cargo run --quiet --locked -p pod-cli -- proto check

printf '\nAll checks passed.\n'
