#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

cmd="${1:-run}"
if [[ $# -gt 0 ]]; then
  shift
fi

case "$cmd" in
  test)
    cargo test --workspace "$@"
    ;;
  build)
    cargo build --workspace --lib --bins --examples "$@"
    ;;
  clippy)
    cargo clippy --workspace --all-targets -- -D warnings "$@"
    ;;
  check)
    cargo run -p fyre-showcase-app --bin fyre-gtk-showcase -- --check "$@"
    ;;
  run)
    cargo run -p fyre-showcase-app --bin fyre-gtk-showcase -- "$@"
    ;;
  starter)
    cargo run -p fyre-gtk --example fyre_starter -- "$@"
    ;;
  help|-h|--help)
    cat <<'EOF'
Usage: ./scripts/run-showcase.sh <command> [args...]

Commands:
  test                 Run the full workspace conformance test suite
  build                Build all workspace crates, showcase app, and fyre_starter example
  clippy               Run strict workspace clippy (-D warnings)
  check                Run headless 16-route zero-diagnostic verification (--check)
  run [cli-args...]    Launch the native GTK 4 + Libadwaita 16-route showcase
  starter              Launch the minimal Layer-2 fyre_starter example app

Examples:
  ./scripts/run-showcase.sh run --route /vss --inspector
  ./scripts/run-showcase.sh run --route /desktop-native
  ./scripts/run-showcase.sh check
EOF
    ;;
  *)
    echo "Unknown command: $cmd" >&2
    echo "Run './scripts/run-showcase.sh help' for usage." >&2
    exit 1
    ;;
esac
