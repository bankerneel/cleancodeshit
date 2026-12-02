import json
import math
import os
from pathlib import Path
import selectors
import signal
import subprocess
import sys
import time


PHASE_PREFIX = b"CCS_DESKTOP_PHASE "
GATE_PREFIX = "CCS_DESKTOP_GATE "
PROCESS_PREFIX = "CCS_DESKTOP_PROCESS "
RSS_INTERVAL = 0.25


def process_tree(root):
    records = {}
    children = {}
    for path in Path("/proc").iterdir():
        if not path.name.isdecimal():
            continue
        try:
            # The command name in stat can contain spaces and parentheses.
            fields = (path / "stat").read_bytes().rsplit(b")", 1)[1].split()
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        if fields[0] == b"Z":
            continue
        pid = int(path.name)
        children.setdefault(int(fields[1]), []).append(pid)
        records[pid] = (int(fields[19]), int(fields[11]) + int(fields[12]), int(fields[21]))

    tree = {}
    pending = [root]
    while pending:
        pid = pending.pop()
        if pid in records:
            started, cpu, rss = records[pid]
            tree[pid, started] = (cpu, rss)
            pending.extend(children.get(pid, ()))
    return tree


class ProcessMeasurements:
    def __init__(self, root, launched):
        self.root = root
        self.next_rss = None
        self.idle_start = None
        self.report = {
            "launch_epoch_ms": launched,
            "idle_seconds": None,
            "idle_cpu_percent": None,
            "idle_process_set_stable": None,
            "scan_peak_rss_bytes": None,
            "scan_rss_samples": 0,
        }

    def rss(self):
        tree = process_tree(self.root)
        if tree:
            rss = sum(pages for _, pages in tree.values()) * os.sysconf("SC_PAGE_SIZE")
            self.report["scan_peak_rss_bytes"] = max(self.report["scan_peak_rss_bytes"] or 0, rss)
            self.report["scan_rss_samples"] += 1
        self.next_rss = time.monotonic() + RSS_INTERVAL

    def phase(self, phase):
        if phase == "idle_start":
            self.idle_start = time.monotonic(), process_tree(self.root)
        elif phase == "idle_end" and self.idle_start:
            start_time, start_tree = self.idle_start
            elapsed = time.monotonic() - start_time
            tree = process_tree(self.root)
            stable = bool(tree) and tree.keys() == start_tree.keys()
            self.report["idle_seconds"] = elapsed
            self.report["idle_process_set_stable"] = stable
            if stable:
                ticks = sum(cpu - start_tree[key][0] for key, (cpu, _) in tree.items())
                self.report["idle_cpu_percent"] = 100 * ticks / os.sysconf("SC_CLK_TCK") / elapsed
        elif phase == "scan_start":
            self.rss()
        elif phase == "scan_end":
            self.rss()
            self.next_rss = None


def stop_group(pid, sig):
    try:
        os.killpg(pid, sig)
    except ProcessLookupError:
        pass


def terminate(signum, _frame):
    raise SystemExit(128 + signum)


def run(app):
    signal.signal(signal.SIGTERM, terminate)
    deadline = time.monotonic() + 90
    launched = time.time_ns() / 1_000_000
    process = subprocess.Popen([app], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
    metrics = ProcessMeasurements(process.pid, launched)
    try:
        pending = b""
        with process.stdout, selectors.DefaultSelector() as ready:
            ready.register(process.stdout, selectors.EVENT_READ)
            while (now := time.monotonic()) < deadline:
                if metrics.next_rss is not None and now >= metrics.next_rss:
                    metrics.rss()
                wake = deadline if metrics.next_rss is None else min(deadline, metrics.next_rss)
                if not ready.select(max(0, wake - time.monotonic())):
                    continue
                data = os.read(process.stdout.fileno(), 8192)
                if not data:
                    return process.wait(timeout=max(0, deadline - time.monotonic()))
                sys.stdout.buffer.write(data)
                sys.stdout.buffer.flush()
                *lines, pending = (pending + data).split(b"\n")
                for line in lines:
                    if line.startswith(PHASE_PREFIX):
                        metrics.phase(json.loads(line[len(PHASE_PREFIX):]))
        print("Desktop gate timed out.", file=sys.stderr)
        return 124
    except subprocess.TimeoutExpired:
        print("Desktop gate timed out.", file=sys.stderr)
        return 124
    finally:
        stop_group(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            stop_group(process.pid, signal.SIGKILL)
            process.wait()
        stop_group(process.pid, signal.SIGKILL)
        print(PROCESS_PREFIX + json.dumps(metrics.report), flush=True)


def summarize(session, logs):
    issues = []

    def read_report(scenario, prefix, label):
        log = Path(logs, f"{session}-{scenario}.log")
        matches = [line[len(prefix):] for line in log.read_text(errors="replace").splitlines()
                   if line.startswith(prefix)]
        if len(matches) != 1:
            issues.append(f"Expected one {label} report in {log.name}, got {len(matches)}.")
            return {}
        data = json.loads(matches[0])
        if data.get("error"):
            issues.append(data["error"])
        return data

    performance = read_report("performance", GATE_PREFIX, "WebKit")
    reduced = read_report("reduced", GATE_PREFIX, "WebKit")
    process = read_report("performance", PROCESS_PREFIX, "process")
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

    def format_metric(value, unit):
        if value is None or not math.isfinite(value) or value < 0:
            return "Unavailable"
        return f"{value:.2f} {unit}"

    def launch_to(key):
        start = process.get("launch_epoch_ms")
        end = performance.get(key)
        return format_metric(None if start is None or end is None else end - start, "ms")

    rss = process.get("scan_peak_rss_bytes")
    summary = "\n".join([
        f"### Linux desktop gate ({session})", "", "| Phase | Frame intervals | p50 (ms) | p95 (ms) |",
        "| --- | ---: | ---: | ---: |", *frames, "",
        "Intervals use consecutive, unfiltered WebKit requestAnimationFrame timestamps with nearest-rank percentiles.",
        "WebKit can quantize these timestamps. Idle is a diagnostic baseline.",
        f"Scanned rows {entries}, peak mounted rows {mounted}.",
        f"Simple rendering {'passed' if simple else 'failed'}. System reduced-motion fallback {'passed' if reduced_fallback else 'failed'}.",
        f"WebKit reported prefers-reduced-motion={performance_preference} with GTK animations enabled and "
        f"{reduced_preference} with GTK animations disabled.", "",
        "| Diagnostic | Measurement |", "| --- | ---: |",
        f"| Launch to first paint (Paint Timing API) | {launch_to('first_paint_epoch_ms')} |",
        f"| Launch to first contentful paint (Paint Timing API) | {launch_to('first_contentful_paint_epoch_ms')} |",
        f"| Launch to first render opportunity (two frame callbacks) | {launch_to('first_render_opportunity_epoch_ms')} |",
        f"| Launch to scan control ready | {launch_to('interactive_epoch_ms')} |",
        f"| Scan click to render opportunity | {format_metric(performance.get('scan_input_ms'), 'ms')} |",
        f"| Scroll key to render opportunity | {format_metric(performance.get('scroll_input_ms'), 'ms')} |",
        f"| Clean click to render opportunity | {format_metric(performance.get('clean_input_ms'), 'ms')} |",
        f"| Idle app tree CPU (one logical core = 100%) | {format_metric(process.get('idle_cpu_percent'), '%')} |",
        f"| Idle sample duration | {format_metric(process.get('idle_seconds'), 's')} |",
        f"| 10k scan peak sampled app tree RSS | {format_metric(None if rss is None else rss / 2**20, 'MiB')} |",
        f"| Scan RSS samples | {process.get('scan_rss_samples', 0)} |", "",
        "Input is injected in the webview and checked for the expected UI state, then timed through two frame callbacks.",
        "The process tree includes WebKit child processes. RSS uses Linux procfs, with shared pages counted per process.",
        "Idle CPU is unavailable if the observed process set changes between the two snapshots.",
        "Hosted software rendering measures callback pacing and excludes OS input delivery and physical display presentation.",
        "Physical 60 Hz displays and NVIDIA on X11 and Wayland require hardware testing.", "",
        *(f"- {issue}" for issue in issues), "",
    ])
    print(summary)
    Path(logs, f"{session}-summary.md").write_text(summary, encoding="utf-8")
    if destination := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(destination, "a", encoding="utf-8") as artifact:
            artifact.write(summary + "\n")
    return int(bool(issues))


if __name__ == "__main__":
    mode, *arguments = sys.argv[1:]
    if mode == "run":
        sys.exit(run(*arguments))
    if mode == "summarize":
        sys.exit(summarize(*arguments))
    sys.exit(f"Unknown mode: {mode}")
