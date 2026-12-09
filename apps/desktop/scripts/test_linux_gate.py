import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

HARNESS = Path(__file__).with_name("linux-gate.py")
GATE_PREFIX = "CCS_DESKTOP_GATE "
PROCESS_PREFIX = "CCS_DESKTOP_PROCESS "


def frame_section(frames, p50_ms, p95_ms):
    return {
        "frames": frames,
        "p50_ms": p50_ms,
        "p95_ms": p95_ms,
        "mean_ms": p95_ms,
        "max_ms": p95_ms,
        "over_limit": 0,
        "over_double": 0,
        "histogram": [[round(p95_ms), frames]],
        "main_p50_ms": 1.0,
        "main_p95_ms": 2.0,
        "main_max_ms": 3.0,
        "integer_timestamps": 0.0,
    }


def performance_report():
    return {
        "first_paint_epoch_ms": 10120.0,
        "first_contentful_paint_epoch_ms": 10250.0,
        "first_render_opportunity_epoch_ms": 10080.0,
        "interactive_epoch_ms": 10400.0,
        "scan_input_ms": 12.5,
        "scan_handler_ms": 1.25,
        "scroll_input_ms": 3.5,
        "clean_input_ms": 9.75,
        "clean_handler_ms": 0.5,
        "entries": 10000,
        "mounted_rows": 35,
        "idle": frame_section(90, 16.0, 17.0),
        "scan_and_scroll": frame_section(120, 8.0, 16.0),
        "scroll_only": frame_section(90, 8.0, 16.0),
        "vortex": frame_section(60, 8.0, 16.5),
        "cross_origin_isolated": True,
        "now_resolution_ms": 1.0,
        "prefers_reduced_motion": False,
        "reduced_motion": False,
        "simple_rendering": True,
        "error": None,
    }


def process_report():
    return {
        "launch_epoch_ms": 10000.0,
        "idle_seconds": 2.2,
        "idle_cpu_percent": 0.5,
        "idle_process_set_stable": True,
        "scan_peak_rss_bytes": 209715200,
        "scan_rss_samples": 17,
        "idle_end_processes": [
            {"name": "app", "rss_bytes": 104857600, "pss_bytes": 52428800},
            {"name": "webview", "rss_bytes": 52428800, "pss_bytes": 33554432},
        ],
        "scan_end_processes": [
            {"name": "app", "rss_bytes": 157286400, "pss_bytes": 100663296},
            {"name": "webview", "rss_bytes": 104857600, "pss_bytes": 67108864},
        ],
    }


def reduced_report():
    return {"prefers_reduced_motion": True, "reduced_motion": True, "error": None}


def no_scroll_report():
    report = performance_report()
    report.update({
        "scroll_input_ms": None,
        "scenario": "no-scroll",
        "no_scroll": True,
        "scan_initial_scroll_top_px": 0.0,
        "scan_max_scroll_top_delta_px": 0.0,
        "scrolled_during_scan": False,
        "scan_no_scroll": frame_section(120, 8.0, 16.0),
        "scan_and_scroll": None,
        "scroll_only": None,
    })
    return report


class SummarizeTest(unittest.TestCase):
    def run_summarize(self, logs):
        env = {key: value for key, value in os.environ.items() if key != "GITHUB_STEP_SUMMARY"}
        return subprocess.run(
            [sys.executable, str(HARNESS), "summarize", "x11", str(logs)],
            capture_output=True, text=True, env=env, timeout=30, check=False)

    def write_log(self, logs, scenario, gate=None, process=None):
        lines = []
        if gate is not None:
            lines.append(GATE_PREFIX + json.dumps(gate))
        if process is not None:
            lines.append(PROCESS_PREFIX + json.dumps(process))
        text = "\n".join(lines) + "\n" if lines else ""
        Path(logs, f"x11-{scenario}.log").write_text(text, encoding="utf-8")

    def test_complete_report(self):
        with tempfile.TemporaryDirectory() as logs:
            self.write_log(logs, "performance", performance_report(), process_report())
            self.write_log(logs, "reduced", reduced_report())
            diagnostic = performance_report()
            diagnostic["vortex"] = frame_section(60, 10.0, 20.0)
            self.write_log(logs, "cpu-raster", diagnostic, {"scan_peak_rss_bytes": 104857600})

            result = self.run_summarize(logs)

            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            summary_md = Path(logs, "x11-summary.md").read_text(encoding="utf-8")
            self.assertIn("### Linux desktop gate (x11)", summary_md)
            data = json.loads(Path(logs, "x11-summary.json").read_text(encoding="utf-8"))
            self.assertEqual(data["schema"], "ccs-linux-gate-summary")
            self.assertEqual(data["schema_version"], 1)
            self.assertEqual(data["session"], "x11")
            self.assertEqual(data["workload"], {"scenario": "performance", "entries": 10000, "mounted_rows": 35})
            self.assertTrue(data["outcome"]["passed"])
            self.assertEqual(data["outcome"]["issues"], [])
            self.assertTrue(data["outcome"]["simple_rendering"])
            self.assertTrue(data["outcome"]["reduced_motion_fallback"])
            self.assertEqual(data["outcome"]["prefers_reduced_motion"], {"performance": False, "reduced": True})
            self.assertEqual(data["frames"]["scan_and_scroll"]["frames"], 120)
            self.assertEqual(data["frames"]["scan_and_scroll"]["p95_ms"], 16.0)
            self.assertEqual(data["frames"]["vortex"]["frames"], 60)
            self.assertEqual(data["frames"]["vortex"]["p95_ms"], 16.5)
            self.assertEqual(data["startup_ms"], {
                "first_paint": 120.0,
                "first_contentful_paint": 250.0,
                "first_render_opportunity": 80.0,
                "interactive": 400.0,
            })
            self.assertEqual(data["input_ms"]["scan"], 12.5)
            self.assertEqual(data["input_ms"]["scroll"], 3.5)
            self.assertEqual(data["memory"]["peak_sampled_scan_rss_bytes"], 209715200)
            self.assertEqual(data["memory"]["scan_rss_samples"], 17)
            self.assertEqual(data["memory"]["idle_end"]["rss_bytes"], 104857600 + 52428800)
            self.assertEqual(data["memory"]["idle_end"]["pss_bytes"], 52428800 + 33554432)
            self.assertEqual(data["memory"]["scan_end"]["rss_bytes"], 157286400 + 104857600)
            self.assertEqual(data["memory"]["scan_end"]["pss_bytes"], 100663296 + 67108864)
            self.assertEqual(data["diagnostic_cpu_raster"]["frames"]["vortex"]["p95_ms"], 20.0)
            self.assertEqual(data["diagnostic_cpu_raster"]["peak_sampled_scan_rss_bytes"], 104857600)
            # The no-scroll run is opt-in, so it is absent unless its log is present.
            self.assertIsNone(data["diagnostic_no_scroll"])
            self.assertNotIn("no scroll during scan", summary_md)

    def test_partial_report_preserves_unknowns_as_null(self):
        with tempfile.TemporaryDirectory() as logs:
            performance = performance_report()
            performance["first_paint_epoch_ms"] = None
            performance["scan_input_ms"] = None
            performance["mounted_rows"] = None
            performance["vortex"] = None
            process = {
                "launch_epoch_ms": 10000.0,
                "idle_seconds": 2.2,
                "idle_cpu_percent": None,
                "idle_process_set_stable": False,
                "scan_peak_rss_bytes": None,
                "scan_rss_samples": 0,
                "idle_end_processes": [{"name": "app", "rss_bytes": 104857600, "pss_bytes": None}],
                "scan_end_processes": None,
            }
            self.write_log(logs, "performance", performance, process)
            self.write_log(logs, "reduced", reduced_report())

            result = self.run_summarize(logs)

            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertTrue(Path(logs, "x11-summary.md").exists())
            data = json.loads(Path(logs, "x11-summary.json").read_text(encoding="utf-8"))
            self.assertFalse(data["outcome"]["passed"])
            self.assertTrue(any("Flush vortex" in issue for issue in data["outcome"]["issues"]))
            self.assertEqual(data["workload"]["entries"], 10000)
            self.assertIsNone(data["workload"]["mounted_rows"])
            self.assertEqual(data["frames"]["scan_and_scroll"]["p95_ms"], 16.0)
            self.assertFalse(data["frames"]["vortex"]["available"])
            self.assertIsNone(data["frames"]["vortex"]["p95_ms"])
            self.assertIsNone(data["frames"]["vortex"]["frames"])
            self.assertIsNone(data["startup_ms"]["first_paint"])
            self.assertEqual(data["startup_ms"]["first_render_opportunity"], 80.0)
            self.assertIsNone(data["input_ms"]["scan"])
            self.assertIsNone(data["idle"]["cpu_percent"])
            self.assertFalse(data["idle"]["process_set_stable"])
            self.assertIsNone(data["memory"]["peak_sampled_scan_rss_bytes"])
            self.assertEqual(data["memory"]["scan_rss_samples"], 0)
            self.assertTrue(data["memory"]["idle_end"]["available"])
            self.assertEqual(data["memory"]["idle_end"]["rss_bytes"], 104857600)
            self.assertIsNone(data["memory"]["idle_end"]["pss_bytes"])
            self.assertIsNone(data["memory"]["idle_end"]["processes"][0]["pss_bytes"])
            self.assertFalse(data["memory"]["scan_end"]["available"])
            self.assertIsNone(data["memory"]["scan_end"]["processes"])
            self.assertIsNone(data["memory"]["scan_end"]["rss_bytes"])
            self.assertIsNone(data["memory"]["scan_end"]["pss_bytes"])
            self.assertIsNone(data["diagnostic_cpu_raster"])

    def test_no_scroll_diagnostic_is_surfaced_when_requested(self):
        with tempfile.TemporaryDirectory() as logs:
            self.write_log(logs, "performance", performance_report(), process_report())
            self.write_log(logs, "reduced", reduced_report())
            process = process_report()
            process["scan_peak_rss_bytes"] = 314572800
            process["scan_rss_samples"] = 23
            self.write_log(logs, "no-scroll", no_scroll_report(), process)

            result = self.run_summarize(logs)

            # Diagnostic evidence only: it never changes the gate result.
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            summary_md = Path(logs, "x11-summary.md").read_text(encoding="utf-8")
            self.assertIn("default compositing, no scroll during scan (not gated)", summary_md)
            self.assertIn("Scenario: no-scroll", summary_md)
            self.assertIn("Entries: 10000", summary_md)
            self.assertIn("Scrolled during scan: False", summary_md)
            self.assertIn("Scroll verification passed", summary_md)
            self.assertIn("Peak sampled app tree RSS 300.00 MiB", summary_md)
            self.assertIn("same installed app binary", summary_md)
            self.assertIn("| Scan end | webview |", summary_md)
            data = json.loads(Path(logs, "x11-summary.json").read_text(encoding="utf-8"))
            self.assertTrue(data["outcome"]["passed"])
            diagnostic = data["diagnostic_no_scroll"]
            self.assertEqual(diagnostic["scenario"], "no-scroll")
            self.assertEqual(diagnostic["entries"], 10000)
            self.assertEqual(diagnostic["mounted_rows"], 35)
            self.assertTrue(diagnostic["no_scroll"])
            self.assertFalse(diagnostic["scrolled_during_scan"])
            self.assertEqual(diagnostic["scan_initial_scroll_top_px"], 0.0)
            self.assertEqual(diagnostic["scan_max_scroll_top_delta_px"], 0.0)
            self.assertIsNone(diagnostic["error"])
            self.assertEqual(diagnostic["frames"]["idle"]["frames"], 90)
            self.assertEqual(diagnostic["frames"]["scan_no_scroll"]["frames"], 120)
            self.assertEqual(diagnostic["idle"]["cpu_percent"], 0.5)
            self.assertEqual(diagnostic["peak_sampled_scan_rss_bytes"], 314572800)
            self.assertEqual(diagnostic["scan_rss_samples"], 23)
            self.assertEqual(diagnostic["idle_end"]["rss_bytes"], 104857600 + 52428800)
            self.assertEqual(diagnostic["scan_end"]["rss_bytes"], 157286400 + 104857600)
            self.assertEqual(diagnostic["scan_end"]["pss_bytes"], 100663296 + 67108864)
            self.assertEqual(diagnostic["scan_end"]["processes"][1]["name"], "webview")

    def test_no_scroll_diagnostic_absent_mislabelled_and_scrolled(self):
        with tempfile.TemporaryDirectory() as logs:
            self.write_log(logs, "performance", performance_report(), process_report())
            self.write_log(logs, "reduced", reduced_report())
            result = self.run_summarize(logs)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            data = json.loads(Path(logs, "x11-summary.json").read_text(encoding="utf-8"))
            self.assertIsNone(data["diagnostic_no_scroll"])
            self.assertNotIn("no scroll during scan", Path(logs, "x11-summary.md").read_text(encoding="utf-8"))

        with tempfile.TemporaryDirectory() as logs:
            self.write_log(logs, "performance", performance_report(), process_report())
            self.write_log(logs, "reduced", reduced_report())
            # A default-gate report under the no-scroll name is not evidence.
            self.write_log(logs, "no-scroll", performance_report(), process_report())
            result = self.run_summarize(logs)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            summary_md = Path(logs, "x11-summary.md").read_text(encoding="utf-8")
            self.assertIn("did not produce a valid no-scroll report", summary_md)
            data = json.loads(Path(logs, "x11-summary.json").read_text(encoding="utf-8"))
            self.assertIsNone(data["diagnostic_no_scroll"])

        with tempfile.TemporaryDirectory() as logs:
            self.write_log(logs, "performance", performance_report(), process_report())
            self.write_log(logs, "reduced", reduced_report())
            scrolled = no_scroll_report()
            scrolled.update({
                "scan_max_scroll_top_delta_px": 132.0,
                "scrolled_during_scan": True,
                "error": "The virtual list scrolled during the no-scroll diagnostic scan.",
            })
            self.write_log(logs, "no-scroll", scrolled, process_report())
            result = self.run_summarize(logs)
            # A failed scroll check is surfaced, but still does not gate.
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            summary_md = Path(logs, "x11-summary.md").read_text(encoding="utf-8")
            self.assertIn("Scroll verification did not pass", summary_md)
            self.assertIn("Scrolled during scan: True", summary_md)
            data = json.loads(Path(logs, "x11-summary.json").read_text(encoding="utf-8"))
            self.assertTrue(data["outcome"]["passed"])
            self.assertTrue(data["diagnostic_no_scroll"]["scrolled_during_scan"])
            self.assertEqual(data["diagnostic_no_scroll"]["scan_max_scroll_top_delta_px"], 132.0)
            self.assertIn("scrolled during", data["diagnostic_no_scroll"]["error"])

    def test_no_scroll_diagnostic_separates_scroll_check_from_late_error(self):
        with tempfile.TemporaryDirectory() as logs:
            self.write_log(logs, "performance", performance_report(), process_report())
            self.write_log(logs, "reduced", reduced_report())
            diagnostic = no_scroll_report()
            diagnostic["error"] = "Follow-up assertion failed."
            process = process_report()
            process["idle_cpu_percent"] = None
            process["scan_end_processes"] = [{"name": "webview", "rss_bytes": None, "pss_bytes": None}]
            self.write_log(logs, "no-scroll", diagnostic, process)

            result = self.run_summarize(logs)

            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            summary = Path(logs, "x11-summary.md").read_text(encoding="utf-8")
            self.assertIn("Scroll verification passed", summary)
            self.assertIn("No-scroll diagnostic error: Follow-up assertion failed.", summary)
            self.assertIn("Idle app tree CPU (%): Unavailable", summary)
            self.assertIn("| Scan end | webview | Unavailable | Unavailable |", summary)

    def test_summary_rejects_invalid_numeric_measurements(self):
        summary_data = runpy.run_path(str(HARNESS))["summary_data"]
        with tempfile.TemporaryDirectory() as logs:
            for value in (10 ** 400, float("inf"), float("nan"), -1, True):
                with self.subTest(value=value):
                    data = summary_data("x11", logs, {"scan_input_ms": value}, {}, {}, [])
                    self.assertIsNone(data["input_ms"]["scan"])


if __name__ == "__main__":
    unittest.main()
