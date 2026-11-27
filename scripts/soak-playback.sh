#!/usr/bin/env bash
# Soak-test daemon playback memory: sample RSS, decoder children, fds and
# threads over a long playback loop, then compare growth against the P4
# budget in the performance notes (NFR-PERF-3: ≤ 30 MiB static / ≤ 120 MiB video).
#
# The daemon is a child of this script, so its RSS and those of any external
# decoder processes it spawns are observable directly. No numbers are
# synthesised: a dry run performs no measurement and writes nothing.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
profile=release
owld=""
owlctl=""
fixture="$root/crates/owld-media/tests/fixtures/video-5frame.mp4"
media_backend=auto

duration=600
interval=5
warmup=30
budget_mib=120
max_growth_pct=10
out_dir=""
dry_run=0

usage() {
    cat <<'EOF'
Usage: scripts/soak-playback.sh [options]

Play a video wallpaper on loop for a long period and record the daemon's
memory behaviour. Fails when RSS exceeds the NFR-PERF-3 video budget or grows
more than --max-growth-pct across the run.

Options:
  --duration SECONDS     Playback/sampling duration (default 600)
  --interval SECONDS     Sampling period (default 5)
  --warmup SECONDS       Samples excluded from the growth baseline (default 30)
  --budget-mib MIB       RSS ceiling for the daemon (default 120, TRD P4);
                         0 disables the ceiling and keeps the growth check
  --max-growth-pct PCT   Allowed RSS growth after warmup (default 10)
  --fixture PATH         Video to play (default: committed 5-frame mp4)
  --media-backend NAME   auto, gstreamer, or ffmpeg (default auto); pin this
                         when comparing runs on machines with partial VA-API
  --out DIR              Output directory (default: target/soak)
  --profile NAME         release or debug build under target/ (default release)
  --dry-run              Validate prerequisites and print the plan; no session
  -h, --help             Show this help

Requires a live Hyprland session (wayland + hypr sockets under
$XDG_RUNTIME_DIR), which is why the CI headless smoke test cannot run it.

Exit codes: 0 pass, 1 budget/growth failure, 2 usage or missing files,
3 no compositor session.
EOF
}

die() {
    printf 'soak-playback: %s\n' "$*" >&2
    exit 2
}

need_number() {
    case "$2" in
        '' | *[!0-9]*) die "$1 must be a non-negative integer (got '$2')" ;;
    esac
}

while (($# > 0)); do
    case "$1" in
        --duration) need_number "$1" "${2:-}"; duration=$2; shift 2 ;;
        --interval) need_number "$1" "${2:-}"; interval=$2; shift 2 ;;
        --warmup) need_number "$1" "${2:-}"; warmup=$2; shift 2 ;;
        --budget-mib) need_number "$1" "${2:-}"; budget_mib=$2; shift 2 ;;
        --max-growth-pct) need_number "$1" "${2:-}"; max_growth_pct=$2; shift 2 ;;
        --fixture) fixture=${2:-}; shift 2 ;;
        --media-backend) media_backend=${2:-}; shift 2 ;;
        --out) out_dir=${2:-}; shift 2 ;;
        --profile) profile=${2:-}; shift 2 ;;
        --dry-run) dry_run=1; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown argument '$1' (see --help)" ;;
    esac
done

((duration > 0)) || die "--duration must be greater than zero"
((interval > 0)) || die "--interval must be greater than zero"
((warmup < duration)) || die "--warmup must be shorter than --duration"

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
case "$media_backend" in
    auto | gstreamer | ffmpeg) ;;
    *) die "--media-backend must be auto, gstreamer, or ffmpeg (got '$media_backend')" ;;
esac
command -v python3 >/dev/null || die "python3 is required for JSON sampling"
command -v awk >/dev/null || die "awk is required"

out_dir=${out_dir:-"$root/target/soak"}
csv="$out_dir/soak.csv"
summary="$out_dir/summary.txt"

if ((dry_run)); then
    cat <<EOF
soak-playback dry run — no playback, no measurements
  profile:       $profile
  daemon:        $owld
  cli:           $owlctl
  fixture:       $fixture ($fixture_size bytes; ${fixture_meta:-resolution unknown}, source ${fixture_fps:-?} fps)
  media backend: $media_backend
  duration:      ${duration}s (${interval}s sampling, ${warmup}s warmup)
  rss ceiling:   ${budget_mib} MiB (0 = disabled)
  growth limit:  ${max_growth_pct}% after warmup
  csv:           $csv
  summary:       $summary
  compositor:    ${XDG_RUNTIME_DIR:+XDG_RUNTIME_DIR set}${XDG_RUNTIME_DIR:-XDG_RUNTIME_DIR unset (runtime check will fail with exit 3)}
EOF
    exit 0
fi

# --- Live session -----------------------------------------------------------

: "${XDG_RUNTIME_DIR:?soak-playback: XDG_RUNTIME_DIR is unset; no Wayland session}"
real_runtime=$XDG_RUNTIME_DIR
shopt -s nullglob
sockets=("$real_runtime"/wayland-*)
shopt -u nullglob
if ((${#sockets[@]} == 0)); then
    printf 'soak-playback: no wayland socket under %s; nothing to play on\n' "$real_runtime" >&2
    exit 3
fi

mkdir -p "$out_dir"
sandbox="$(mktemp -d)"
daemon_pid=""

cleanup() {
    if [[ -n "$daemon_pid" ]] && kill -0 "$daemon_pid" 2>/dev/null; then
        "$owlctl" --socket "$sandbox/runtime/owld/socket" kill >/dev/null 2>&1 || true
        for _ in $(seq 1 20); do
            kill -0 "$daemon_pid" 2>/dev/null || break
            sleep 0.1
        done
        kill -0 "$daemon_pid" 2>/dev/null && kill -9 "$daemon_pid" 2>/dev/null || true
        wait "$daemon_pid" 2>/dev/null || true
    fi
    rm -rf "$sandbox"
}
trap cleanup EXIT INT TERM

mkdir -p "$sandbox/runtime" "$sandbox/config" "$sandbox/state" "$sandbox/cache"
chmod 700 "$sandbox/runtime"
for socket in "$real_runtime"/wayland-*; do
    ln -sfn "$socket" "$sandbox/runtime/$(basename "$socket")"
done
[[ -d "$real_runtime/hypr" ]] && ln -sfn "$real_runtime/hypr" "$sandbox/runtime/hypr"

config="$sandbox/config/owld/config.toml"
mkdir -p "$(dirname "$config")"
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

export XDG_RUNTIME_DIR="$sandbox/runtime"
export XDG_CONFIG_HOME="$sandbox/config"
export XDG_STATE_HOME="$sandbox/state"
export XDG_CACHE_HOME="$sandbox/cache"
socket="$XDG_RUNTIME_DIR/owld/socket"

"$owld" --config "$config" >"$sandbox/daemon.log" 2>&1 &
daemon_pid=$!

for _ in $(seq 1 100); do
    [[ -S "$socket" ]] && break
    kill -0 "$daemon_pid" 2>/dev/null || {
        printf 'soak-playback: daemon exited during startup:\n' >&2
        tail -20 "$sandbox/daemon.log" >&2 || true
        exit 3
    }
    sleep 0.1
done
[[ -S "$socket" ]] || { printf 'soak-playback: daemon socket never appeared\n' >&2; exit 3; }

"$owlctl" --socket "$socket" set "$fixture" --transition none >/dev/null
"$owlctl" --socket "$socket" playback loop 0 5 >/dev/null

# Descendants: the decoder may live in-process or in a spawned backend
# process; sum every child's RSS so a leak cannot hide outside the daemon.
descendant_pids() {
    local queue=("$1") pid child
    while ((${#queue[@]} > 0)); do
        pid=${queue[0]}
        queue=("${queue[@]:1}")
        for child in $(pgrep -P "$pid" 2>/dev/null || true); do
            printf '%s\n' "$child"
            queue+=("$child")
        done
    done
}

proc_kib() {
    awk '/^VmRSS:/ { print $2; found=1 } END { if (!found) print 0 }' "/proc/$1/status" 2>/dev/null || echo 0
}

sample() {
    local pids child_kib=0 fd_count=0 thread_count=0 frames=0 pid
    pids=$(descendant_pids "$daemon_pid")
    for pid in $pids; do
        child_kib=$((child_kib + $(proc_kib "$pid")))
    done
    fd_count=$(find "/proc/$daemon_pid/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)
    thread_count=$(awk '/^Threads:/ { print $2 }' "/proc/$daemon_pid/status" 2>/dev/null || echo 0)
    frames=$("$owlctl" --socket "$socket" --json stats 2>/dev/null |
        python3 -c 'import json,sys; d=json.load(sys.stdin); print(sum(row.get("frames_presented") or 0 for row in d.get("stats", [])))' 2>/dev/null || echo 0)
    printf '%s,%s,%s,%s,%s,%s,%s\n' \
        "$1" "$(proc_kib "$daemon_pid")" "${pids//$'\n'/+}" "$child_kib" \
        "$fd_count" "$thread_count" "$frames"
}

printf 'timestamp_s,daemon_rss_kib,child_pids,child_rss_kib,fd_count,thread_count,frames_presented\n' >"$csv"
start_epoch=$(date +%s)
: >"$summary"

declare -a rss_values=() times=()
while :; do
    now=$(( $(date +%s) - start_epoch ))
    ((now <= duration)) || break
    line=$(sample "$now")
    printf '%s\n' "$line" >>"$csv"
    IFS=, read -r t rss _ _ fds threads frames <<<"$line"
    times+=("$t")
    rss_values+=("$rss")
    sleep "$interval"
done

# Summary: least-squares slope over samples after warmup, in KiB/min.
read -r slope_kib_min min_kib max_kib base_kib last_kib last_fds last_threads first_fds first_threads < <(
    python3 - "$csv" "$warmup" <<'PY'
import csv, sys

path, warmup = sys.argv[1], float(sys.argv[2])
rows = []
with open(path, newline="") as fh:
    for row in csv.DictReader(fh):
        rows.append((float(row["timestamp_s"]), int(row["daemon_rss_kib"]),
                     int(row["fd_count"]), int(row["thread_count"])))

if not rows:
    print("0 0 0 0 0 0 0 0 0")
    raise SystemExit
base_rows = [r for r in rows if r[0] >= warmup] or rows[-1:]
base = base_rows[0][1]
n = len(base_rows)
sx = sum(r[0] for r in base_rows)
sy = sum(r[1] for r in base_rows)
sxx = sum(r[0] * r[0] for r in base_rows)
sxy = sum(r[0] * r[1] for r in base_rows)
denom = n * sxx - sx * sx
slope = (n * sxy - sx * sy) / denom * 60 if denom else 0.0
print(f"{slope:.1f} {min(r[1] for r in rows)} {max(r[1] for r in rows)} {base} "
      f"{rows[-1][1]} {rows[-1][2]} {rows[-1][3]} {rows[0][2]} {rows[0][3]}")
PY
)

growth_kib=$((max_kib - base_kib))
# Peak RSS of the daemon's child processes (external decoders). Sampling covers
# the whole run, so this is a peak, not an end-of-run reading; 0 means the
# decoder ran inside the daemon (GStreamer software decode) and children held
# no measurable share.
peak_child_kib=$(awk -F, 'NR > 1 { if ($4 + 0 > m) m = $4 + 0 } END { printf "%d", m + 0 }' "$csv")
peak_child_procs=$(awk -F, 'NR > 1 && $3 != "" { n = split($3, a, "+"); if (n > m) m = n } END { printf "%d", m + 0 }' "$csv")
if ((base_kib > 0)); then
    growth_pct=$(awk -v g="$growth_kib" -v b="$base_kib" 'BEGIN { printf "%.1f", g / b * 100 }')
else
    growth_pct="0.0"
fi

fail=0
reasons=()
if ((budget_mib > 0)) && ((max_kib > budget_mib * 1024)); then
    fail=1
    reasons+=("max RSS ${max_kib} KiB exceeds ${budget_mib} MiB NFR-PERF-3 budget")
fi
if awk -v g="$growth_pct" -v m="$max_growth_pct" 'BEGIN { exit !(g > m) }'; then
    fail=1
    reasons+=("RSS grew ${growth_pct}% after warmup (limit ${max_growth_pct}%)")
fi

{
    printf 'soak-playback summary\n'
    printf '  profile:          %s (target/%s)\n' "$profile" "$profile"
    printf '  fixture:          %s\n' "$fixture"
    printf '  duration:         %ss (%ss warmup, %ss sampling)\n' "$duration" "$warmup" "$interval"
    printf '  samples:          %s\n' "${#times[@]}"
    printf '  RSS start/min/max/end: %s / %s / %s / %s KiB\n' "${rss_values[0]:-0}" "$min_kib" "$max_kib" "$last_kib"
    printf '  RSS baseline after warmup: %s KiB\n' "$base_kib"
    printf '  peak child RSS:   %s KiB (%s child process(es) at peak; 0 = decoder ran in the daemon process)\n' "$peak_child_kib" "$peak_child_procs"
    printf '  growth after warmup: %s KiB (%s%%)\n' "$growth_kib" "$growth_pct"
    printf '  least-squares slope: %s KiB/min\n' "$slope_kib_min"
    printf '  fds start/end:    %s / %s\n' "$first_fds" "$last_fds"
    printf '  threads start/end: %s / %s\n' "$first_threads" "$last_threads"
    printf '  csv:              %s\n' "$csv"
    if ((fail)); then
        printf '  result:           FAIL\n'
        for reason in "${reasons[@]}"; do printf '    - %s\n' "$reason"; done
    else
        printf '  result:           PASS\n'
    fi
} | tee "$summary"

# An explicit `exit` is required: bash 5.3 skips EXIT traps when the script
# ends on a *successful* arithmetic command under `set -e`, which would leave
# the daemon and the sandbox behind.
if ((fail == 0)); then exit 0; fi
exit 1
