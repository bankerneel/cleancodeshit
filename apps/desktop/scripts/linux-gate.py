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
            "idle_end_processes": None,
            "scan_end_processes": None,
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
            self.report["idle_end_processes"] = memory_breakdown(self.root)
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
            self.report["scan_end_processes"] = memory_breakdown(self.root)


def memory_breakdown(root):
    """Per-process RSS and PSS for the app tree. PSS splits shared pages between the processes sharing them."""
    page = os.sysconf("SC_PAGE_SIZE")
    processes = []
    for pid, _ in process_tree(root):
        base = Path("/proc", str(pid))
        try:
            name = (base / "comm").read_text().strip()
            rss = int((base / "statm").read_text().split()[1]) * page
            pss = None
            for line in (base / "smaps_rollup").read_text().splitlines():
                if line.startswith("Pss:"):
                    pss = int(line.split()[1]) * 1024
                    break
        except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError, IndexError):
            continue
        processes.append({"name": name, "rss_bytes": rss, "pss_bytes": pss})
    processes.sort(key=lambda process: process["rss_bytes"], reverse=True)
    return processes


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


def diagnostic_comparison(session, logs):
    """Report the same page with WebKit accelerated compositing disabled. This run never fails the gate."""
    log = Path(logs, f"{session}-cpu-raster.log")
    lines = ["#### Diagnostic: WebKit accelerated compositing disabled (not gated)", ""]
    try:
        text = log.read_text(errors="replace").splitlines()
        gate = [line[len(GATE_PREFIX):] for line in text if line.startswith(GATE_PREFIX)]
        proc = [line[len(PROCESS_PREFIX):] for line in text if line.startswith(PROCESS_PREFIX)]
        data = json.loads(gate[0])
        process = json.loads(proc[0])
        rss = process.get("scan_peak_rss_bytes")
        lines += ["| Phase | Frame intervals | p50 (ms) | p95 (ms) | Main thread p50 (ms) | Main thread p95 (ms) |",
                  "| --- | ---: | ---: | ---: | ---: | ---: |"]
        for name, key in (("Idle", "idle"), ("Scan and scroll", "scan_and_scroll"),
                          ("Scroll only", "scroll_only"), ("Flush vortex", "vortex")):
            m = data.get(key) or {}
            lines.append(f"| {name} | {m.get('frames', 'Missing')} | {m.get('p50_ms', 'Missing')} | {m.get('p95_ms', 'Missing')} "
                         f"| {m.get('main_p50_ms', 'Missing')} | {m.get('main_p95_ms', 'Missing')} |")
        lines += ["", f"Peak sampled app tree RSS {'Unavailable' if rss is None else f'{rss / 2**20:.2f} MiB'}. "
                  "This run sets WEBKIT_DISABLE_COMPOSITING_MODE=1 to separate the GL compositing path from page work. "
                  "It is evidence only and does not change the gate."]
    except (OSError, ValueError, IndexError, KeyError):
        lines.append("The diagnostic run did not produce a report.")
    return lines


def no_scroll_comparison(session, logs):
    """Opt-in default-compositing run with the list held still during the scan.

    Absent unless the harness flag ran it. Never fails the gate, and never
    presents its numbers as comparable with another run on its own: pairing
    needs the same installed app, session and 10,000-item mock fixture.
    """
    log = Path(logs, f"{session}-no-scroll.log")
    if not log.exists():
        return []
    lines = ["#### Diagnostic: default compositing, no scroll during scan (not gated)", ""]
    try:
        text = log.read_text(errors="replace").splitlines()
        gate = json.loads(next(line[len(GATE_PREFIX):] for line in text if line.startswith(GATE_PREFIX)))
        process = json.loads(next(line[len(PROCESS_PREFIX):] for line in text if line.startswith(PROCESS_PREFIX)))
        if not isinstance(gate, dict) or not isinstance(process, dict):
            raise ValueError("diagnostic report is not an object")
        if gate.get("scenario") != "no-scroll" or gate.get("no_scroll") is not True:
            raise ValueError("diagnostic report is not labelled no-scroll")
    except (OSError, ValueError, StopIteration):
        lines.append("The no-scroll diagnostic run did not produce a valid no-scroll report.")
        return lines
    rss = process.get("scan_peak_rss_bytes")
    peak = (f"{rss / 2**20:.2f} MiB" if isinstance(rss, (int, float)) and not isinstance(rss, bool)
            and math.isfinite(rss) and rss >= 0 else "Unavailable")
    verified = gate.get("entries") == 10_000 and gate.get("scrolled_during_scan") is False and not gate.get("error")
    lines += ["| Phase | Frame intervals | p50 (ms) | p95 (ms) | Main thread p50 (ms) | Main thread p95 (ms) |",
              "| --- | ---: | ---: | ---: | ---: | ---: |"]
    for name, key in (("Idle", "idle"), ("Scan (no scroll)", "scan_no_scroll")):
        m = gate.get(key) or {}
        lines.append(f"| {name} | {m.get('frames', 'Missing')} | {m.get('p50_ms', 'Missing')} | {m.get('p95_ms', 'Missing')} "
                     f"| {m.get('main_p50_ms', 'Missing')} | {m.get('main_p95_ms', 'Missing')} |")
    lines += ["",
              f"Scenario: {gate.get('scenario')}. Entries: {gate.get('entries')}. "
              f"Initial scan scrollTop (px): {gate.get('scan_initial_scroll_top_px')}. "
              f"Max scrollTop change during scan (px): {gate.get('scan_max_scroll_top_delta_px')}. "
              f"Scrolled during scan: {gate.get('scrolled_during_scan')}.",
              f"Scroll verification {'passed' if verified else 'did not pass'}. "
              f"Peak sampled app tree RSS {peak}. "
              f"Idle app tree CPU: {process.get('idle_cpu_percent')}. Idle sample (s): {process.get('idle_seconds')}.",
              "This run keeps default compositing (WEBKIT_DISABLE_COMPOSITING_MODE is not set for it) and holds the "
              "virtual list scroll position fixed, so its scan covers scan updates without scroll-driven row changes. "
              "Treat this as a paired measurement with the performance run only when the same installed app binary, "
              "session and 10,000-item mock fixture were used; this summary does not establish that by itself. "
              "It is evidence only and does not change the gate.",
              "", "App tree memory for the no-scroll run:", "",
              "| Moment | Process | RSS (MiB) | PSS (MiB) |", "| --- | --- | ---: | ---: |"]
    for label, key in (("Idle end", "idle_end_processes"), ("Scan end", "scan_end_processes")):
        for row in process.get(key) or []:
            if isinstance(row, dict):
                rss_bytes = row.get("rss_bytes")
                rss_mib = (rss_bytes / 2**20 if isinstance(rss_bytes, (int, float)) and not isinstance(rss_bytes, bool)
                           and math.isfinite(rss_bytes) and rss_bytes >= 0 else 0.0)
                pss = row.get("pss_bytes")
                pss_mib = (f"{pss / 2**20:.1f}" if isinstance(pss, (int, float)) and not isinstance(pss, bool)
                           and math.isfinite(pss) and pss >= 0 else "Unavailable")
                lines.append(f"| {label} | {row.get('name')} | {rss_mib:.1f} | {pss_mib} |")
    if gate.get("error"):
        lines += ["", f"No-scroll diagnostic error: {gate.get('error')}"]
    lines.append("")
    return lines


# Machine-readable counterpart to the Markdown summary, written next to it as
# "<session>-summary.json" (schema "ccs-linux-gate-summary", version 1). Units appear
# in field or group names. "available" means the source section is nonempty. Each
# missing or invalid measurement is null. A memory total is null unless every
# process in the snapshot reported that metric. PSS is recorded at idle end and
# scan end. Scan RSS is the only peak sampled memory figure.
def _measurement(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    try:
        return value if math.isfinite(value) and value >= 0 else None
    except OverflowError:
        return None


def _count(value):
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def _flag(value):
    return value if isinstance(value, bool) else None


def _text(value):
    return value if isinstance(value, str) else None


def _duration_ms(start, end):
    start, end = _measurement(start), _measurement(end)
    if start is None or end is None:
        return None
    duration = end - start
    return duration if math.isfinite(duration) and duration >= 0 else None


def _frame_section(metrics):
    unavailable = {"available": False, "frames": None, "p50_ms": None, "p95_ms": None,
                   "main_p50_ms": None, "main_p95_ms": None}
    if not isinstance(metrics, dict) or not metrics:
        return unavailable
    return {"available": True, "frames": _count(metrics.get("frames")),
            "p50_ms": _measurement(metrics.get("p50_ms")), "p95_ms": _measurement(metrics.get("p95_ms")),
            "main_p50_ms": _measurement(metrics.get("main_p50_ms")),
            "main_p95_ms": _measurement(metrics.get("main_p95_ms"))}


def _memory_snapshot(processes):
    unavailable = {"available": False, "processes": None, "rss_bytes": None, "pss_bytes": None}
    if not isinstance(processes, list) or not processes:
        return unavailable
    rows = []
    for process in processes:
        if not isinstance(process, dict):
            process = {}
        rows.append({"name": _text(process.get("name")), "rss_bytes": _count(process.get("rss_bytes")),
                     "pss_bytes": _count(process.get("pss_bytes"))})

    def total(key):
        values = [row[key] for row in rows]
        return sum(values) if all(value is not None for value in values) else None

    return {"available": True, "processes": rows, "rss_bytes": total("rss_bytes"), "pss_bytes": total("pss_bytes")}


def _diagnostic_data(session, logs):
    # Best-effort copy of the non-gating cpu-raster diagnostic run, parsed the same
    # way diagnostic_comparison reads it. Null when that run produced no report.
    try:
        lines = Path(logs, f"{session}-cpu-raster.log").read_text(errors="replace").splitlines()
        gate = json.loads(next(line[len(GATE_PREFIX):] for line in lines if line.startswith(GATE_PREFIX)))
        process = json.loads(next(line[len(PROCESS_PREFIX):] for line in lines if line.startswith(PROCESS_PREFIX)))
    except (OSError, ValueError, StopIteration):
        return None
    if not isinstance(gate, dict) or not isinstance(process, dict):
        return None
    return {
        "frames": {key: _frame_section(gate.get(key)) for key in ("idle", "scan_and_scroll", "scroll_only", "vortex")},
        "peak_sampled_scan_rss_bytes": _count(process.get("scan_peak_rss_bytes")),
    }


def _no_scroll_data(session, logs):
    # Best-effort copy of the opt-in no-scroll diagnostic. Null when that run
    # was not requested, produced no report, or did not label itself no-scroll,
    # so a default run is never presented as no-scroll evidence.
    try:
        lines = Path(logs, f"{session}-no-scroll.log").read_text(errors="replace").splitlines()
        gate = json.loads(next(line[len(GATE_PREFIX):] for line in lines if line.startswith(GATE_PREFIX)))
        process = json.loads(next(line[len(PROCESS_PREFIX):] for line in lines if line.startswith(PROCESS_PREFIX)))
    except (OSError, ValueError, StopIteration):
        return None
    if not isinstance(gate, dict) or not isinstance(process, dict):
        return None
    if gate.get("scenario") != "no-scroll" or gate.get("no_scroll") is not True:
        return None
    return {
        "scenario": "no-scroll",
        "entries": _count(gate.get("entries")),
        "mounted_rows": _count(gate.get("mounted_rows")),
        "no_scroll": True,
        "scrolled_during_scan": _flag(gate.get("scrolled_during_scan")),
        "scan_initial_scroll_top_px": _measurement(gate.get("scan_initial_scroll_top_px")),
        "scan_max_scroll_top_delta_px": _measurement(gate.get("scan_max_scroll_top_delta_px")),
        "error": _text(gate.get("error")),
        "frames": {key: _frame_section(gate.get(key)) for key in ("idle", "scan_no_scroll")},
        "idle": {
            "cpu_percent": _measurement(process.get("idle_cpu_percent")),
            "seconds": _measurement(process.get("idle_seconds")),
            "process_set_stable": _flag(process.get("idle_process_set_stable")),
        },
        "peak_sampled_scan_rss_bytes": _count(process.get("scan_peak_rss_bytes")),
        "scan_rss_samples": _count(process.get("scan_rss_samples")),
        "idle_end": _memory_snapshot(process.get("idle_end_processes")),
        "scan_end": _memory_snapshot(process.get("scan_end_processes")),
    }


def summary_data(session, logs, performance, reduced, process, issues):
    launch_epoch_ms = process.get("launch_epoch_ms")
    return {
        "schema": "ccs-linux-gate-summary",
        "schema_version": 1,
        "session": session,
        "workload": {
            "scenario": "performance",
            "entries": _count(performance.get("entries")),
            "mounted_rows": _count(performance.get("mounted_rows")),
        },
        "outcome": {
            "passed": not issues,
            "issues": list(issues),
            "simple_rendering": _flag(performance.get("simple_rendering")),
            "reduced_motion_fallback": _flag(reduced.get("reduced_motion")),
            "prefers_reduced_motion": {
                "performance": _flag(performance.get("prefers_reduced_motion")),
                "reduced": _flag(reduced.get("prefers_reduced_motion")),
            },
            "cross_origin_isolated": _flag(performance.get("cross_origin_isolated")),
            "performance_error": _text(performance.get("error")),
            "reduced_error": _text(reduced.get("error")),
        },
        "frames": {key: _frame_section(performance.get(key))
                   for key in ("idle", "scan_and_scroll", "scroll_only", "vortex")},
        "startup_ms": {
            "first_paint": _duration_ms(launch_epoch_ms, performance.get("first_paint_epoch_ms")),
            "first_contentful_paint": _duration_ms(
                launch_epoch_ms, performance.get("first_contentful_paint_epoch_ms")),
            "first_render_opportunity": _duration_ms(
                launch_epoch_ms, performance.get("first_render_opportunity_epoch_ms")),
            "interactive": _duration_ms(launch_epoch_ms, performance.get("interactive_epoch_ms")),
        },
        "input_ms": {
            "scan": _measurement(performance.get("scan_input_ms")),
            "scan_handler": _measurement(performance.get("scan_handler_ms")),
            "scroll": _measurement(performance.get("scroll_input_ms")),
            "clean": _measurement(performance.get("clean_input_ms")),
            "clean_handler": _measurement(performance.get("clean_handler_ms")),
            "now_resolution": _measurement(performance.get("now_resolution_ms")),
        },
        "idle": {
            "cpu_percent": _measurement(process.get("idle_cpu_percent")),
            "seconds": _measurement(process.get("idle_seconds")),
            "process_set_stable": _flag(process.get("idle_process_set_stable")),
        },
        "memory": {
            "peak_sampled_scan_rss_bytes": _count(process.get("scan_peak_rss_bytes")),
            "scan_rss_samples": _count(process.get("scan_rss_samples")),
            "idle_end": _memory_snapshot(process.get("idle_end_processes")),
            "scan_end": _memory_snapshot(process.get("scan_end_processes")),
        },
        "diagnostic_cpu_raster": _diagnostic_data(session, logs),
        "diagnostic_no_scroll": _no_scroll_data(session, logs),
    }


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

    def evidence_row(name, metrics):
        if not metrics:
            return f"| {name} | Missing | | | | | | | |"
        histogram = " ".join(f"{ms}:{count}" for ms, count in metrics.get("histogram", []))
        return (
            f"| {name} | {metrics.get('mean_ms', 0):.2f} | {metrics.get('max_ms', 0):.1f} "
            f"| {metrics.get('over_limit', 0)} | {metrics.get('over_double', 0)} "
            f"| {metrics.get('main_p50_ms', 0):.1f} | {metrics.get('main_p95_ms', 0):.1f} "
            f"| {metrics.get('integer_timestamps', 0):.2f} | {histogram} |"
        )

    def memory_rows(label, processes):
        rows = []
        for process in processes or []:
            pss = process.get("pss_bytes")
            rows.append(
                f"| {label} | {process.get('name')} | {process.get('rss_bytes', 0) / 2**20:.1f} "
                f"| {'Unavailable' if pss is None else f'{pss / 2**20:.1f}'} |"
            )
        if processes:
            rss = sum(process.get("rss_bytes", 0) for process in processes)
            known = [process["pss_bytes"] for process in processes if process.get("pss_bytes") is not None]
            pss = f"{sum(known) / 2**20:.1f}" if len(known) == len(processes) else "Unavailable"
            rows.append(f"| {label} | Sum | {rss / 2**20:.1f} | {pss} |")
        return rows

    def format_metric(value, unit):
        if value is None or not math.isfinite(value) or value < 0:
            return "Unavailable"
        return f"{value:.2f} {unit}"

    def launch_to(key):
        return format_metric(_duration_ms(process.get("launch_epoch_ms"), performance.get(key)), "ms")

    rss = process.get("scan_peak_rss_bytes")
    summary = "\n".join([
        f"### Linux desktop gate ({session})", "",
        "Experimental Linux preview under hosted software rendering (informational; hardware X11/Wayland and NVIDIA require physical testing).", "",
        "| Phase | Frame intervals | p50 (ms) | p95 (ms) |",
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
        "#### Raw frame evidence", "",
        "| Phase | Mean (ms) | Max (ms) | Over 16.7 ms | Over 33.4 ms | Main thread p50 (ms) | Main thread p95 (ms) "
        "| Integer timestamps | Rounded interval counts (ms:count) |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
        evidence_row("Idle", performance.get("idle")),
        evidence_row("Scan and scroll", performance.get("scan_and_scroll")),
        evidence_row("Scroll only (diagnostic)", performance.get("scroll_only")),
        evidence_row("Flush vortex", performance.get("vortex")),
        "",
        "Main thread time runs from the animation frame callback to the next task, so it covers script, style, layout "
        "and paint recording but not rasterization, compositing or presentation in other threads and processes.",
        f"Cross-origin isolated: {performance.get('cross_origin_isolated')}. "
        f"Smallest observed performance.now() step: {format_metric(performance.get('now_resolution_ms'), 'ms')}.",
        f"Scan click handler time {format_metric(performance.get('scan_handler_ms'), 'ms')}, "
        f"clean click handler time {format_metric(performance.get('clean_handler_ms'), 'ms')}.", "",
        "#### App tree memory", "",
        "| Moment | Process | RSS (MiB) | PSS (MiB) |", "| --- | --- | ---: | ---: |",
        *memory_rows("Idle end", process.get("idle_end_processes")),
        *memory_rows("Scan end", process.get("scan_end_processes")),
        "", "PSS divides shared pages among the processes that map them, so the PSS sum is a fairer total than the RSS sum. "
        "RSS remains the budget measurement.", "",
        *diagnostic_comparison(session, logs), "",
        *no_scroll_comparison(session, logs),
        *(f"- {issue}" for issue in issues), "",
    ])
    print(summary)
    Path(logs, f"{session}-summary.md").write_text(summary, encoding="utf-8")
    report = summary_data(session, logs, performance, reduced, process, issues)
    Path(logs, f"{session}-summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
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
