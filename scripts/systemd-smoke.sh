#!/usr/bin/env bash
# P6 systemd gate: the daemon starts from a unit, the socket is 0600, and
# `Restart=on-failure` really restarts it after a kill (FR-OPS-1).
#
# Runs the *system* manager because hosted CI has no lingering user manager.
# That is still the same unit content and the same daemon; only the instance
# differs, and the script says which one it proved.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
owld="$root/target/release/owld"
unit=/etc/systemd/system/owld-smoke.service
socket=/run/owld/socket

[ -x "$owld" ] || { echo "build first: cargo build --release" >&2; exit 2; }
[ "$(id -u)" -eq 0 ] || { echo "run as root (system manager): sudo $0" >&2; exit 2; }

cleanup() { systemctl stop owld-smoke.service >/dev/null 2>&1 || true; rm -f "$unit"; }
trap cleanup EXIT

cat > "$unit" <<UNIT
[Unit]
Description=OWLD smoke test
[Service]
Type=simple
ExecStart=$owld
Environment=HOME=/root
Environment=XDG_RUNTIME_DIR=/run
Restart=on-failure
RestartSec=1
RuntimeDirectory=owld
RuntimeDirectoryMode=0700
UMask=0077
[Install]
WantedBy=multi-user.target
UNIT

systemctl daemon-reload
systemctl start owld-smoke.service
# A cold CI runner can take several seconds to initialise wgpu before the IPC
# socket exists, so wait 30 s and print the unit's own diagnostics on failure.
for _ in $(seq 1 300); do [ -S "$socket" ] && break; sleep 0.1; done
[ -S "$socket" ] || {
  echo "FAIL: daemon did not create $socket" >&2
  systemctl status owld-smoke.service --no-pager >&2 || true
  journalctl -u owld-smoke.service --no-pager -n 50 >&2 || true
  exit 1
}

mode=$(stat -c '%a' "$socket")
[ "$mode" = "600" ] || { echo "FAIL: socket mode is $mode, expected 600" >&2; exit 1; }
echo "PASS: socket mode 600"

first=$(systemctl show -p MainPID --value owld-smoke.service)
kill -9 "$first"
for _ in $(seq 1 50); do
  second=$(systemctl show -p MainPID --value owld-smoke.service)
  [ "$second" != "0" ] && [ "$second" != "$first" ] && break
  sleep 0.2
done
[ "${second:-0}" != "0" ] && [ "$second" != "$first" ] \
  || { echo "FAIL: systemd did not restart the daemon after SIGKILL" >&2; exit 1; }
echo "PASS: restarted after kill ($first -> $second)"

systemctl stop owld-smoke.service
echo "PASS: systemd gate"
