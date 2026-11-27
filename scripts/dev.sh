#!/usr/bin/env bash
# Run the whole OWLD stack for manual testing:
#   * builds the daemon and CLI (release by default)
#   * installs the bundled shader packs into the user shader directory
#   * starts `owld` in the background
#   * shows a quick health check
#   * launches the Tauri control panel in the foreground
#
# Usage:
#   ./scripts/dev.sh                 release daemon + GUI (builds everything)
#   ./scripts/dev.sh --debug         debug daemon + GUI
#   ./scripts/dev.sh --no-gui        daemon + CLI only (headless-friendly)
#   ./scripts/dev.sh --no-build      reuse existing binaries
#
# The daemon is only stopped on exit if this script started it. If another
# `owld` already owns the socket, the script attaches to it and leaves it alone.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
profile="release"
build=1
gui=1

usage() {
  sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --debug) profile="debug" ;;
    --no-build) build=0 ;;
    --no-gui) gui=0 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
  echo "error: XDG_RUNTIME_DIR is not set; run this from a graphical session" >&2
  exit 1
fi
if [ -z "${WAYLAND_DISPLAY:-}" ]; then
  echo "error: WAYLAND_DISPLAY is not set; run this from a Wayland session" >&2
  exit 1
fi
if [ -z "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && [ -z "${CAELESTIA_SHELL:-}" ]; then
  echo "note: no Hyprland/Caelestia session detected; the generic layer-shell backend will be used" >&2
fi

bin_dir="$root/target/$profile"
daemon="$bin_dir/owld"
ctl="$bin_dir/owlctl"
socket="$XDG_RUNTIME_DIR/owld/socket"
log="$root/target/owld-dev.log"

daemon_pid=""
own_daemon=0

cleanup() {
  status=$?
  if [ "$own_daemon" = 1 ] && [ -x "$ctl" ]; then
    "$ctl" kill >/dev/null 2>&1 || true
    [ -n "$daemon_pid" ] && wait "$daemon_pid" 2>/dev/null || true
    rm -f "$socket"
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

if [ "$build" = 1 ]; then
  echo "==> building owld and owlctl ($profile)"
  cargo build --profile "$profile" -p owld -p owlctl --manifest-path "$root/Cargo.toml"
fi
if [ ! -x "$daemon" ] || [ ! -x "$ctl" ]; then
  echo "error: missing $daemon or $ctl; run without --no-build" >&2
  exit 1
fi

# Seed the shader gallery without overwriting packs the user edited.
shader_dir="${XDG_DATA_HOME:-$HOME/.local/share}/owld/shaders"
mkdir -p "$shader_dir"
for pack in "$root"/assets/shaders/*; do
  [ -d "$pack" ] || continue
  name="$(basename "$pack")"
  if [ ! -e "$shader_dir/$name" ]; then
    cp -r "$pack" "$shader_dir/$name"
    echo "    installed shader pack: $name"
  fi
done

if [ -S "$socket" ] && "$ctl" hello >/dev/null 2>&1; then
  echo "==> using the running owld daemon at $socket"
else
  # A stale socket from a crashed daemon is removed by owld on startup, but a
  # dead process can leave one behind that makes the wait loop ambiguous.
  if [ -S "$socket" ]; then
    rm -f "$socket"
  fi
  mkdir -p "$(dirname "$socket")"
  echo "==> starting daemon: $daemon"
  RUST_LOG="${RUST_LOG:-info}" "$daemon" >"$log" 2>&1 &
  daemon_pid=$!
  own_daemon=1

  for _ in $(seq 1 150); do
    if "$ctl" hello >/dev/null 2>&1; then
      break
    fi
    if ! kill -0 "$daemon_pid" 2>/dev/null; then
      echo "error: owld exited during startup" >&2
      tail -40 "$log" >&2 || true
      exit 1
    fi
    sleep 0.1
  done

  if ! "$ctl" hello >/dev/null 2>&1; then
    echo "error: owld did not answer on $socket" >&2
    tail -40 "$log" >&2 || true
    exit 1
  fi
  echo "    log: $log"
fi

echo "==> health check"
"$ctl" hello
"$ctl" monitors

if [ "$gui" = 0 ]; then
  echo
  echo "owld is running in the background. Useful commands:"
  echo "  $ctl set /path/to/wallpaper.png"
  echo "  $ctl set shader:aurora"
  echo "  $ctl stats"
  echo "  $ctl kill"
  if [ "$own_daemon" = 1 ]; then
    echo
    echo "Press Ctrl-C to stop the daemon."
    wait "$daemon_pid"
  fi
  exit 0
fi

cd "$root/app"
if ! command -v pnpm >/dev/null 2>&1; then
  echo "error: pnpm is required for the GUI: https://pnpm.io/installation" >&2
  exit 1
fi
if [ ! -d node_modules ]; then
  echo "==> installing GUI dependencies"
  pnpm install
fi

echo "==> launching OWLD control panel (Ctrl-C stops everything)"
pnpm tauri:dev
