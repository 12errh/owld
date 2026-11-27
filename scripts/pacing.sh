#!/usr/bin/env bash
# Measure playback pacing at configured per-output FPS caps (P4).
#
# Each repetition restarts the daemon with `[outputs."<name>"] fps_cap = N`
# because the cap is configuration, not runtime IPC. Presented-frame deltas
# from `owlctl --json stats` give the observed rate; the spread of one-second
# intervals gives the jitter. Results are written under target/ and are
# always measured, never inferred.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
profile=release
owld=""
owlctl=""
fixture="$root/crates/owld-media/tests/fixtures/anim-3frame.gif"
media_backend=auto
out="$root/target/pacing.md"

caps="2,5,10,15,30,60"
reps=3
seconds=20
dry_run=0
wanted_output=""

usage() {
    cat <<'EOF'
Usage: scripts/pacing.sh [options]

Play the committed video fixture at 15/30/60 fps caps and record observed
frame rate plus jitter. Requires a live Hyprland session; the daemon is
restarted for every repetition. Writes target/pacing.md.

Options:
  --caps LIST        Comma-separated caps (default 2,5,10,15,30,60; caps
                     above the fixture's source rate flatten, proving the
                     ceiling only throttles)
  --reps N           Repetitions per cap (default 3)
  --seconds N        Sampling window per repetition (default 20)
  --output NAME      Output to test (default: first from owlctl monitors)
  --fixture PATH     Media to play (default: committed 32×32 3-frame GIF at
                     10 fps, small enough that software decode is not the
                     bottleneck)
  --media-backend NAME
                     auto, gstreamer, or ffmpeg (default auto); pin this when
                     comparing runs on machines with partial VA-API
  --out PATH         Markdown destination (default target/pacing.md)
  --profile NAME     release or debug build under target/ (default release)
  --dry-run          Print the plan and validate inputs; no session, no write
  -h, --help         Show this help

Exit codes: 0 measured, 1 some repetitions failed, 2 usage/files,
3 no compositor session.
EOF
}

die() {
    printf 'pacing: %s\n' "$*" >&2
    exit 2
}

need_number() {
    case "$2" in
        '' | *[!0-9]*) die "$1 must be a non-negative integer (got '$2')" ;;
    esac
}

while (($# > 0)); do
    case "$1" in
        --caps) caps=${2:-}; shift 2 ;;
        --reps) need_number "$1" "${2:-}"; reps=$2; shift 2 ;;
        --seconds) need_number "$1" "${2:-}"; seconds=$2; shift 2 ;;
        --output) wanted_output=${2:-}; shift 2 ;;
        --fixture) fixture=${2:-}; shift 2 ;;
        --media-backend) media_backend=${2:-}; shift 2 ;;
        --out) out=${2:-}; shift 2 ;;
        --profile) profile=${2:-}; shift 2 ;;
        --dry-run) dry_run=1; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown argument '$1' (see --help)" ;;
    esac
done

((reps > 0)) || die "--reps must be greater than zero"
((seconds >= 3)) || die "--seconds must be at least 3"

IFS=',' read -r -a cap_list <<<"$caps"
((${#cap_list[@]} > 0)) || die "--caps must not be empty"
for cap in "${cap_list[@]}"; do
    need_number "cap" "$cap"
    ((cap >= 1 && cap <= 240)) || die "cap '$cap' outside 1..240"
done

case "$profile" in
    release) build_hint="cargo build --release" ;;
    debug) build_hint="cargo build" ;;
    *) die "--profile must be release or debug (got '$profile')" ;;
esac
owld="$root/target/$profile/owld"
owlctl="$root/target/$profile/owlctl"
[[ -x "$owld" ]] || die "daemon not built: $owld (run '$build_hint')"
[[ -x "$owlctl" ]] || die "cli not built: $owlctl (run '$build_hint')"
[[ -f "$fixture" ]] || die "fixture not found: $fixture"
# The daemon only accepts absolute paths (a relative spec is rejected as having
# no file extension), so resolve the argument here rather than failing at apply.
fixture="$(realpath -m -- "$fixture")"
case "$media_backend" in
    auto | gstreamer | ffmpeg) ;;
    *) die "--media-backend must be auto, gstreamer, or ffmpeg (got '$media_backend')" ;;
esac
command -v python3 >/dev/null || die "python3 is required"

# "WIDTHxHEIGHT" plus numeric source fps, from ffprobe when installed. Source
# fps matters: `fps_cap` is a ceiling, so caps above the fixture's own rate
# flatten at the source rate instead of tracking the cap.
fixture_size=$(stat -c '%s' -- "$fixture")
fixture_meta=""
fixture_fps=""
probe_fixture() {
    local meta w h rate
    meta=$(ffprobe -v error -select_streams v:0 \
        -show_entries stream=width,height,avg_frame_rate \
        -of default=nw=1:nk=1 -- "$fixture" 2>/dev/null | paste -sd' ' -) || true
    [[ -n "$meta" ]] || return 0
    read -r w h rate <<<"$meta"
    fixture_meta=$(printf '%s×%s' "$w" "$h")
    fixture_fps=$(awk -v r="$rate" 'BEGIN { split(r, a, "/"); printf "%g", (a[2] ? a[1] / a[2] : a[1]) }')
}
probe_fixture

if ((dry_run)); then
    printf 'pacing dry run — no playback, no measurements, no markdown write\n'
    printf '  profile:   %s (target/%s)\n' "$profile" "$profile"
    printf '  daemon:    %s\n' "$owld"
    printf '  cli:       %s\n' "$owlctl"
    printf '  fixture:   %s (%s bytes; %s, source %s fps)\n' \
        "$fixture" "$fixture_size" "${fixture_meta:-resolution unknown}" "${fixture_fps:-?}"
    printf '  backend:   %s\n' "$media_backend"
    printf '  output:    %s\n' "${wanted_output:-detected via owlctl monitors}"
    printf '  caps:      %s\n' "${cap_list[*]}"
    printf '  reps:      %s × %ss sampling\n' "$reps" "$seconds"
    printf '  markdown:  %s\n' "$out"
    exit 0
fi

# --- Live session -----------------------------------------------------------

: "${XDG_RUNTIME_DIR:?pacing: XDG_RUNTIME_DIR is unset; no Wayland session}"
real_runtime=$XDG_RUNTIME_DIR
shopt -s nullglob
sockets=("$real_runtime"/wayland-*)
shopt -u nullglob
if ((${#sockets[@]} == 0)); then
    printf 'pacing: no wayland socket under %s; nothing to play on\n' "$real_runtime" >&2
    exit 3
fi

sandbox="$(mktemp -d)"
daemon_pid=""
rows=()
notes=()

kill_daemon() {
    [[ -n "$daemon_pid" ]] || return 0
    if kill -0 "$daemon_pid" 2>/dev/null; then
        "$owlctl" --socket "$socket" kill >/dev/null 2>&1 || true
        for _ in $(seq 1 20); do
            kill -0 "$daemon_pid" 2>/dev/null || break
            sleep 0.1
        done
        kill -0 "$daemon_pid" 2>/dev/null && kill -9 "$daemon_pid" 2>/dev/null || true
        wait "$daemon_pid" 2>/dev/null || true
    fi
    daemon_pid=""
}

cleanup() {
    kill_daemon
    rm -rf "$sandbox"
}
trap cleanup EXIT INT TERM

mkdir -p "$sandbox/runtime" "$sandbox/config" "$sandbox/state" "$sandbox/cache"
chmod 700 "$sandbox/runtime"
for socket_path in "$real_runtime"/wayland-*; do
    ln -sfn "$socket_path" "$sandbox/runtime/$(basename "$socket_path")"
done
[[ -d "$real_runtime/hypr" ]] && ln -sfn "$real_runtime/hypr" "$sandbox/runtime/hypr"

export XDG_RUNTIME_DIR="$sandbox/runtime"
export XDG_CONFIG_HOME="$sandbox/config"
export XDG_STATE_HOME="$sandbox/state"
export XDG_CACHE_HOME="$sandbox/cache"
socket="$XDG_RUNTIME_DIR/owld/socket"
config="$sandbox/config/owld/config.toml"
mkdir -p "$(dirname "$config")"

write_config() {
    local cap=${1:-}
    cat >"$config" <<EOF
schema = 1

[shell]
backend = "hyprland"

[media]
backend = "$media_backend"

[render]
allow_transitions = ["none"]
default_transition = { name = "none", duration_ms = 0, fps = 60 }
EOF
    if [[ -n "$cap" ]]; then
        cat >>"$config" <<EOF

[outputs."$test_output"]
fps_cap = $cap
EOF
    fi
}

start_daemon() {
    local cap=${1:-}
    kill_daemon
    rm -f "$socket"
    write_config "$cap"
    "$owld" --config "$config" >"$sandbox/daemon.log" 2>&1 &
    daemon_pid=$!
    for _ in $(seq 1 100); do
        [[ -S "$socket" ]] && return 0
        if ! kill -0 "$daemon_pid" 2>/dev/null; then
            return 1
        fi
        sleep 0.1
    done
    return 1
}

detect_output() {
    "$owlctl" --socket "$socket" --json monitors |
        python3 -c 'import json,sys; d=json.load(sys.stdin); rows=d.get("outputs") or []; print(rows[0]["name"] if rows else "")'
}

sample_frames() {
    "$owlctl" --socket "$socket" --json stats --monitor "$test_output" |
        python3 -c 'import json,sys
d=json.load(sys.stdin)
rows=d.get("stats") or []
row=next((r for r in rows if r.get("output")==sys.argv[1]), rows[0] if rows else None)
print(int(row.get("frames_presented") or 0) if row else "")' "$test_output"
}

# Probe once to learn the output name (unless the caller pinned it).
test_output=$wanted_output
if [[ -z "$test_output" ]]; then
    if ! start_daemon ""; then
        printf 'pacing: daemon failed to start:\n' >&2
        tail -20 "$sandbox/daemon.log" >&2 || true
        exit 3
    fi
    test_output=$(detect_output)
    kill_daemon
    [[ -n "$test_output" ]] || {
        printf 'pacing: no outputs reported by owlctl monitors; pass --output\n' >&2
        exit 3
    }
fi

for cap in "${cap_list[@]}"; do
    for ((rep = 1; rep <= reps; rep++)); do
        printf 'pacing: cap=%s rep=%s/%s … ' "$cap" "$rep" "$reps"
        if ! start_daemon "$cap"; then
            printf 'daemon failed to start\n'
            rows+=("$cap|$rep|—|—|daemon failed to start")
            notes+=("cap $cap rep $rep: daemon failed to start")
            continue
        fi
        if ! "$owlctl" --socket "$socket" set "$fixture" --transition none >/dev/null 2>&1 ||
            ! "$owlctl" --socket "$socket" playback loop 0 5 >/dev/null 2>&1; then
            printf 'apply/loop failed\n'
            rows+=("$cap|$rep|—|—|apply or loop failed")
            notes+=("cap $cap rep $rep: apply/loop failed")
            continue
        fi
        sleep 2

        samples=$(mktemp)
        start=$(date +%s.%N)
        deadline=$((seconds))
        ok=1
        while :; do
            now=$(date +%s.%N)
            frames=$(sample_frames 2>/dev/null || true)
            if [[ -z "$frames" ]]; then
                ok=0
                break
            fi
            printf '%s %s\n' "$now" "$frames" >>"$samples"
            elapsed=$(awk -v a="$now" -v b="$start" 'BEGIN { printf "%.2f", a - b }')
            awk -v e="$elapsed" -v d="$deadline" 'BEGIN { exit !(e >= d) }' && break
            sleep 1
        done

        if ((ok)) && [[ $(wc -l <"$samples") -ge 2 ]]; then
            read -r observed jitter < <(python3 - "$samples" <<'PY'
import sys
rows = [tuple(map(float, line.split())) for line in open(sys.argv[1]) if line.strip()]
if len(rows) < 2:
    print("0.00 0.00")
    raise SystemExit(1)
(t0, f0), (t1, f1) = rows[0], rows[-1]
observed = (f1 - f0) / (t1 - t0) if t1 > t0 else 0.0
intervals = []
for (ta, fa), (tb, fb) in zip(rows, rows[1:]):
    if tb > ta:
        intervals.append((fb - fa) / (tb - ta))
mean = sum(intervals) / len(intervals) if intervals else 0.0
var = sum((x - mean) ** 2 for x in intervals) / len(intervals) if intervals else 0.0
print(f"{observed:.2f} {var ** 0.5:.2f}")
PY
)
            printf 'observed %s fps, jitter %s\n' "$observed" "$jitter"
            rows+=("$cap|$rep|$observed|$jitter|")
        else
            printf 'sampling failed\n'
            rows+=("$cap|$rep|—|—|sampling failed")
            notes+=("cap $cap rep $rep: sampling failed (daemon exited or stats empty)")
        fi
        rm -f "$samples"
    done
done
kill_daemon

# --- Markdown ---------------------------------------------------------------

mkdir -p "$(dirname "$out")"
cpu=$(awk -F': ' '/model name/ { print $2; exit }' /proc/cpuinfo)
distro=$(awk -F= '/^PRETTY_NAME=/ { gsub(/"/, "", $2); print $2; exit }' /etc/os-release 2>/dev/null || true)
{
    printf '# P4 — playback pacing at configured frame-rate caps\n\n'
    printf 'Generated by `scripts/pacing.sh` on %s.\n\n' "$(date -u '+%Y-%m-%d %H:%M UTC')"
    printf '## Environment\n\n'
    printf -- '- Kernel: `%s`\n' "$(uname -sr)"
    printf -- '- CPU: %s\n' "${cpu:-unknown}"
    printf -- '- Distro: %s\n' "${distro:-unknown}"
    printf -- '- Session: `%s`\n' "${XDG_CURRENT_DESKTOP:-unknown}"
    printf -- '- Output: `%s`\n' "$test_output"
    printf -- '- Daemon profile: `%s` (`target/%s/owld`)\n' "$profile" "$profile"
    printf -- '- Fixture: `%s` (%s bytes; %s, source %s fps)\n' \
        "$fixture" "$fixture_size" "${fixture_meta:-resolution unknown}" "${fixture_fps:-?}"
    printf -- '- Fixture role: the pacing table below was measured on that fixture (the default is the committed 32×32 3-frame GIF, fast enough that software decode is not the bottleneck). The P4 ten-minute soak is a separate run against a generated 1920×1080p30 H.264 fixture at `target/benchmarks/1080p30.mp4` (not committed), summarised under `target/soak-1080p/`.\n'
    printf -- '- Cap semantics: `fps_cap` is a ceiling — the clock sleeps `max(1/cap, frame_delay)` between presentations and each presentation consumes one decoded frame (`crates/owld/src/playback.rs:1365-1371`). Caps above the fixture source rate therefore flatten at that source rate; only caps below it exercise the throttle.\n'
    printf -- '- Method: each repetition restarts the daemon with `[outputs."%s"] fps_cap = N`; `owlctl --json stats` sampled once per second for %ss; observed fps = Δ`frames_presented`/Δt; jitter = population σ of per-interval fps.\n\n' "$test_output" "$seconds"
    printf '## Results\n\n'
    printf '| Cap (fps) | Rep | Observed fps | Jitter (fps σ) | Note |\n'
    printf '|---:|---:|---:|---:|---|\n'
    for row in "${rows[@]}"; do
        IFS='|' read -r cap rep observed jitter note <<<"$row"
        if [[ -z "$note" && -n "$fixture_fps" ]] &&
            awk -v c="$cap" -v f="$fixture_fps" 'BEGIN { exit !(c > f) }'; then
            note="source-bound: cap $cap > $fixture_fps fps source"
        fi
        printf '| %s | %s | %s | %s | %s |\n' "$cap" "$rep" "$observed" "$jitter" "$note"
    done
    printf '\n'
    if ((${#notes[@]} == 0)); then
        printf 'All repetitions completed.\n'
    else
        printf '## Notes\n\n'
        for note in "${notes[@]}"; do printf -- '- %s\n' "$note"; done
    fi
} >"$out"

printf 'pacing: wrote %s\n' "$out"
# An explicit `exit` is required: bash 5.3 skips EXIT traps when the script
# ends on a *successful* arithmetic command under `set -e`, which would skip
# the sandbox cleanup.
if ((${#notes[@]} == 0)); then exit 0; fi
exit 1
