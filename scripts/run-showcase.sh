#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

cmd="${1:-run}"
shift || true

case "$cmd" in
  test)
    echo "==> Running full Fyre GPUI workspace test suite..."
    cargo test --workspace "$@"
    ;;
  clippy)
    echo "==> Running strict Clippy (-D warnings) across all targets..."
    cargo clippy --workspace --all-targets -- -D warnings "$@"
    ;;
  build)
    echo "==> Building Fyre GPUI workspace & starter example..."
    cargo build --workspace --bins --examples "$@"
    ;;
  check)
    echo "==> Running headless 16-route GPUI showcase & starter verification..."
    cargo run -p fyre-showcase-app -- --check "$@"
    cargo run -p fyre-gpui --example fyre_starter -- --check
    ;;
  run)
    echo "==> Launching Fyre GPUI native desktop showcase..."
    cargo run -p fyre-showcase-app -- "$@"
    ;;
  --route|--route=*|--inspector|--check|--bench)
    cargo run -p fyre-showcase-app -- "$cmd" "$@"
    ;;
  -h|--help|help)
    cat <<'EOF'
Fyre GPUI Showcase Runner

Usage:
  ./scripts/run-showcase.sh test                 Run cargo test --workspace
  ./scripts/run-showcase.sh clippy               Run cargo clippy --workspace --all-targets -- -D warnings
  ./scripts/run-showcase.sh build                Build workspace & fyre_starter example
  ./scripts/run-showcase.sh check                Run headless 16-route verification + starter check
  ./scripts/run-showcase.sh run [FLAGS...]       Launch native GPU-accelerated GPUI desktop window
    --route /path                                Start on a specific canonical showcase route
    --inspector                                  Open the 3-tab syntax-highlighted Source Inspector
EOF
    ;;
  *)
    echo "Unknown subcommand: $cmd (try --help)" >&2
    exit 1
    ;;
esac
