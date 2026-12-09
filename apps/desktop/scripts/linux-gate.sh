#!/usr/bin/env bash
set -euo pipefail

session=${1:?provide x11 or wayland}
app=${2:?provide the installed desktop binary}
logs=${3:?provide the report directory}
# Opt-in diagnostic, off by default so normal runs keep their current cost:
#   CCS_LINUX_GATE_NO_SCROLL=1 bash apps/desktop/scripts/linux-gate.sh <session> <app> <logs>
# It adds one default-compositing run that holds the list scroll position
# fixed during the same 10,000-item mock scan. See apps/desktop/README.md.
run_no_scroll=${CCS_LINUX_GATE_NO_SCROLL:-}
case "$run_no_scroll" in
  ''|0) run_no_scroll= ;;
  1) ;;
  *) printf 'CCS_LINUX_GATE_NO_SCROLL must be 1 or unset.\n' >&2; exit 2 ;;
esac
harness=$(dirname -- "${BASH_SOURCE[0]}")/linux-gate.py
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
trap 'exit 130' INT
trap 'exit 143' TERM

export HOME="$scratch/display"
export XDG_RUNTIME_DIR="$scratch/runtime"
export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share" XDG_CACHE_HOME="$HOME/.cache"
install -m 700 -d "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
export CCS_DESKTOP_GATE=1
export LIBGL_ALWAYS_SOFTWARE=1
export GTK_USE_PORTAL=0

case "$session" in
  x11)
    launch=(xvfb-run --auto-servernum --server-args='-screen 0 1280x900x24 -nolisten tcp' env -u WAYLAND_DISPLAY GDK_BACKEND=x11)
    ;;
  wayland)
    # Weston 13 headless already waits 16 ms after each repaint. Use one
    # nominal refresh period as the window so it does not wait another 9 ms
    # before starting each repaint. Keep the real Pixman compositor enabled.
    printf '[core]\nrepaint-window=17\n' > "$scratch/weston.ini"
    weston --backend=headless-backend.so --use-pixman --width=1280 --height=900 --idle-time=0 \
      --socket=ccs-gate --config="$scratch/weston.ini" > "$logs/weston.log" 2>&1 &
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
  # Each diagnostic changes exactly one variable from the performance run and
  # must not leak its setting into the others: cpu-raster disables compositing,
  # no-scroll keeps the default GL path with the scroll position held fixed.
  unset WEBKIT_DISABLE_COMPOSITING_MODE CCS_DESKTOP_GATE_NO_SCROLL
  if [ "$scenario" = cpu-raster ]; then export WEBKIT_DISABLE_COMPOSITING_MODE=1; fi
  if [ "$scenario" = no-scroll ]; then export CCS_DESKTOP_GATE_NO_SCROLL=1; fi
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
  if "${launch[@]}" python3 "$harness" run "$app"; then
    exit 0
  else
    exit_code=$?
    printf 'Desktop %s process exited with status %s.\n' "$scenario" "$exit_code" >&2
    exit "$exit_code"
  fi
) > "$logs/$session-$1.log" 2>&1

status=0
rm -f -- "$logs/$session-no-scroll.log"
launch_gate performance true || status=1
launch_gate reduced false || status=1
launch_gate cpu-raster true || printf 'The diagnostic cpu-raster run did not finish and does not affect the gate.
' >&2
if [ -n "$run_no_scroll" ]; then
  launch_gate no-scroll true || printf 'The diagnostic no-scroll run did not finish and does not affect the gate.
' >&2
  cat "$logs/$session-performance.log" "$logs/$session-reduced.log" "$logs/$session-cpu-raster.log" "$logs/$session-no-scroll.log"
else
  cat "$logs/$session-performance.log" "$logs/$session-reduced.log" "$logs/$session-cpu-raster.log"
fi
python3 "$harness" summarize "$session" "$logs" || status=1
exit "$status"
