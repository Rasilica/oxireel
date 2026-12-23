import hashlib
import io
import json
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

from hevc_speed import digest, main, parse_rss_mib, summarize


class SpeedTests(unittest.TestCase):
    def test_reports_paired_medians(self):
        self.assertEqual(
            summarize([4, 3, 2], [2, 1, 1]),
            {"old_seconds": 3, "new_seconds": 1, "speedup": 2},
        )

    def test_requires_positive_pairs(self):
        for old, new in [([], []), ([3], [1, 2]), ([0], [2]), ([1], [float("nan")])]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                summarize(old, new)


class CliTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.input = self.dir / "in.mp4"
        self.input.write_bytes(b"source")

    def fake(self, name, payload="out", log=None):
        path = self.dir / name
        trace = f'echo {name} >> "{log}"\n' if log else ""
        # $3 is the output path in: hevc-mp4 IN OUT QP PRESET.
        path.write_text(f"#!/bin/sh\n{trace}printf '%s' '{payload}' > \"$3\"\n")
        path.chmod(0o755)
        return str(path)

    def run_cli(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            try:
                code = main([str(a) for a in args])
            except SystemExit as exc:
                code = exc.code
        return code, out.getvalue(), err.getvalue()

    def test_reports_matching_outputs_and_alternates_order(self):
        log = self.dir / "log"
        old, new = self.fake("old", log=log), self.fake("new", log=log)
        code, out, _ = self.run_cli(
            old, new, self.input, "--preset", "archive", "--repeats", 3
        )
        self.assertEqual(code, 0)
        report = json.loads(out)
        self.assertEqual(
            log.read_text().split(), ["old", "new", "new", "old", "old", "new"]
        )
        self.assertEqual(report["output"]["bytes"], 3)
        self.assertEqual(report["output"]["sha256"], hashlib.sha256(b"out").hexdigest())
        self.assertEqual(
            report["input"]["sha256"], hashlib.sha256(b"source").hexdigest()
        )
        self.assertEqual(report["old"]["sha256"], digest(old))
        self.assertEqual(
            (report["qp"], report["repeats"], report["preset"]), (28, 3, "archive")
        )
        self.assertEqual(len(report["seconds"]["old"]), 3)
        self.assertGreater(report["speedup"], 0)
        self.assertEqual(report["rss_mib"] is None, report["old_rss_mib"] is None)

    def test_lean_cli_forwards_preset_to_both_binaries(self):
        log = self.dir / "lean-log"
        old, new = self.dir / "old", self.dir / "new"
        for binary in (old, new):
            binary.write_text(f'#!/bin/sh\necho "$5" >> "{log}"\nprintf out > "$3"\n')
            binary.chmod(0o755)
        code, out, _ = self.run_cli(old, new, self.input, "--preset", "lean", "--repeats", 1)
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)["preset"], "lean")
        self.assertEqual(log.read_text().split(), ["lean", "lean"])

    def test_rejects_output_mismatch_between_versions(self):
        old, new = self.fake("old"), self.fake("new", payload="different")
        code, out, err = self.run_cli(
            old, new, self.input, "--preset", "dense-parallel", "--repeats", 1
        )
        self.assertEqual((code, out), (1, ""))
        self.assertIn("differs", err)

    def test_rejects_empty_output_and_failing_binary(self):
        empty = self.fake("empty", payload="")
        failing = self.dir / "fail"
        failing.write_text("#!/bin/sh\nexit 3\n")
        failing.chmod(0o755)
        for binary, message in [(empty, "empty"), (str(failing), "exited 3")]:
            with self.subTest(message=message):
                code, _, err = self.run_cli(
                    binary, binary, self.input, "--preset", "archive"
                )
                self.assertEqual(code, 1)
                self.assertIn(message, err)

    def test_qp_matches_encoder_range(self):
        good = self.fake("good")
        for qp, expected in [(-1, 2), (0, 0), (51, 0), (52, 2)]:
            with self.subTest(qp=qp):
                code, _, _ = self.run_cli(
                    good,
                    good,
                    self.input,
                    "--preset",
                    "archive",
                    "--repeats",
                    1,
                    "--qp",
                    qp,
                )
                self.assertEqual(code, expected)

    def test_rejects_invalid_options(self):
        good = self.fake("good")
        cases = [
            (good, good, self.input),
            (good, good, self.input, "--preset", "motion"),
            (good, good, self.input, "--preset", "archive", "--repeats", 0),
            (good, good, self.input, "--preset", "archive", "--qp", "x"),
            (good, self.dir / "missing", self.input, "--preset", "archive"),
            (good, self.dir, self.input, "--preset", "archive"),
            (good, good, self.dir / "missing.mp4", "--preset", "archive"),
        ]
        for args in cases:
            with self.subTest(args=args):
                self.assertEqual(self.run_cli(*args)[0], 2)

    def test_parses_macos_peak_rss(self):
        text = "  1.00 real\n  10485760  maximum resident set size\n"
        self.assertEqual(parse_rss_mib(text), 10.0)
        self.assertIsNone(parse_rss_mib("no rss here"))
