#!/usr/bin/env bash
set -euo pipefail

session=${1:?provide x11 or wayland}
app=${2:?provide the installed desktop binary}
logs=${3:?provide the report directory}
mkdir -p "$logs"
scratch=$(mktemp -d)
weston_pid=
cleanup() {
  if [ -n "$weston_pid" ]; then
    kill "$weston_pid" 2>/dev/null || true
    wait "$weston_pid" 2>/dev/null || true
  fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT

export XDG_RUNTIME_DIR="$scratch/runtime"
install -m 700 -d "$XDG_RUNTIME_DIR"
export CCS_DESKTOP_GATE=1
export LIBGL_ALWAYS_SOFTWARE=1
export GTK_USE_PORTAL=0

case "$session" in
  x11)
    launch=(xvfb-run --auto-servernum --server-args='-screen 0 1280x900x24' env -u WAYLAND_DISPLAY GDK_BACKEND=x11)
    ;;
  wayland)
    weston --backend=headless-backend.so --use-pixman --width=1280 --height=900 --idle-time=0 \
      --socket=ccs-gate --no-config > "$logs/weston.log" 2>&1 &
    weston_pid=$!
    for attempt in {1..80}; do
      if [ -S "$XDG_RUNTIME_DIR/ccs-gate" ]; then break; fi
      if ! kill -0 "$weston_pid" 2>/dev/null; then break; fi
      sleep .1
    done
    if [ ! -S "$XDG_RUNTIME_DIR/ccs-gate" ]; then cat "$logs/weston.log"; exit 1; fi
    launch=(env -u DISPLAY WAYLAND_DISPLAY=ccs-gate GDK_BACKEND=wayland)
    ;;
  *) printf 'Unknown session %s\n' "$session" >&2; exit 2 ;;
esac

launch_gate() (
  local scenario=$1 animations=$2
  export HOME="$scratch/$scenario"
  export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share" XDG_CACHE_HOME="$HOME/.cache"
  mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" || exit
  if [ "$session" = wayland ]; then
    # With the settings portal disabled, GDK Wayland reads the desktop GSettings key.
    export GSETTINGS_BACKEND=keyfile
    gsettings set org.gnome.desktop.interface enable-animations "$animations" || exit
    if [ "$(gsettings get org.gnome.desktop.interface enable-animations)" != "$animations" ]; then
      printf 'Could not set the Wayland desktop animation preference to %s.\n' "$animations" >&2
      exit 1
    fi
  else
    mkdir -p "$XDG_CONFIG_HOME/gtk-3.0" || exit
    printf '[Settings]\ngtk-enable-animations=%s\n' "$animations" > "$XDG_CONFIG_HOME/gtk-3.0/settings.ini" || exit
  fi
  if timeout --kill-after=5s 90s "${launch[@]}" "$app"; then
    exit 0
  else
    exit_code=$?
    printf 'Desktop %s process exited with status %s.\n' "$scenario" "$exit_code" >&2
    exit "$exit_code"
  fi
) > "$logs/$session-$1.log" 2>&1

status=0
launch_gate performance true || status=1
launch_gate reduced false || status=1
cat "$logs/$session-performance.log" "$logs/$session-reduced.log"
python3 - "$session" "$logs" <<'PY' || status=1
import json
import math
import os
from pathlib import Path
import sys

session, logs = sys.argv[1:]
issues = []

def read_report(scenario):
    log = Path(logs, f"{session}-{scenario}.log")
    prefix = "CCS_DESKTOP_GATE "
    matches = [line[len(prefix):] for line in log.read_text(errors="replace").splitlines()
               if line.startswith(prefix)]
    if len(matches) != 1:
        issues.append(f"Expected one report in {log.name}, got {len(matches)}.")
        return {}
    data = json.loads(matches[0])
    if data.get("error"):
        issues.append(data["error"])
    return data

performance = read_report("performance")
reduced = read_report("reduced")
entries = performance.get("entries")
mounted = performance.get("mounted_rows")
simple = performance.get("simple_rendering") is True
performance_preference = performance.get("prefers_reduced_motion")
reduced_preference = reduced.get("prefers_reduced_motion")
reduced_fallback = reduced.get("reduced_motion") is True
if entries != 10_000 or not isinstance(mounted, int) or not 1 <= mounted <= 35:
    issues.append("The gate did not verify 10,000 entries with a bounded set of mounted rows.")
if performance_preference is not False or reduced_preference is not True:
    issues.append("WebKit must report full motion with GTK animations enabled and reduced motion with them disabled.")
if not simple:
    issues.append("The simple rendering check did not pass.")
if not reduced_fallback:
    issues.append("The system reduced-motion fallback did not pass.")

frames = []
for name, key in (("Idle", "idle"), ("Scan and scroll", "scan_and_scroll"), ("Flush vortex", "vortex")):
    metrics = performance.get(key) or {}
    p50 = metrics.get("p50_ms")
    p95 = metrics.get("p95_ms")
    count = metrics.get("frames", 0)
    below_limit = isinstance(p95, (float, int)) and math.isfinite(p95) and 0 < p95 < 16.7
    if key != "idle" and (not below_limit or count < 30):
        issues.append(f"{name} must have at least 30 frame intervals and p95 below 16.7 ms.")
    frames.append(f"| {name} | {count} | {p50 if p50 is not None else 'Missing'} | {p95 if p95 is not None else 'Missing'} |")

summary = "\n".join([
    f"### Linux desktop gate ({session})", "", "| Phase | Frame intervals | p50 (ms) | p95 (ms) |",
    "| --- | ---: | ---: | ---: |", *frames, "",
    "Intervals use WebKit requestAnimationFrame timestamps. Idle is a diagnostic baseline.",
    f"Scanned rows {entries}, peak mounted rows {mounted}.",
    f"Simple rendering {'passed' if simple else 'failed'}. System reduced-motion fallback {'passed' if reduced_fallback else 'failed'}.",
    f"WebKit reported prefers-reduced-motion={performance_preference} with GTK animations enabled and "
    f"{reduced_preference} with GTK animations disabled.",
    "Hosted software rendering. Physical 60 Hz displays and NVIDIA hardware were unavailable.", "",
    *(f"- {issue}" for issue in issues), "",
])
print(summary)
if destination := os.environ.get("GITHUB_STEP_SUMMARY"):
    with open(destination, "a", encoding="utf-8") as artifact:
        artifact.write(summary + "\n")
sys.exit(bool(issues))
PY
exit "$status"
