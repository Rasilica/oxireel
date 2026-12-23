"""Run with PYTHONPATH=examples python3 -m unittest discover -s tests."""

import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import corpus


def sample(psnr=40.0, size=200):
    ref = dict(seconds=2.0, rss_mib=16.0, bytes=100, psnr=40.0, ssim=0.99)
    return dict(
        ff=dict(ref, seconds=1.0, rss_mib=4.0, bytes=size, psnr=psnr),
        x265=ref,
        crf=26.5,
        frames=32,
    )


class Corpus(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.report = self.root / "report.json"

    def evaluate(self, mock, *args):
        with patch("corpus.compare", side_effect=mock) as run:
            code = corpus.main([str(self.root), str(self.report), *args])
        return code, json.loads(self.report.read_text()), run.call_count

    def test_distinct_sources_and_median_ratios(self):
        for n in range(100):
            (self.root / f"{n:03}.mp4").write_text(str(n))
        (self.root / "copy.MP4").write_text("1")
        code, data, calls = self.evaluate([sample(40.15)] * 99 + [sample(size=900)])
        self.assertEqual((code, calls), (0, 100))
        self.assertEqual(data["summary"]["matched"], 100)
        self.assertEqual(data["summary"]["duplicates"], 1)
        self.assertEqual(
            data["summary"]["median_ff_over_x265"],
            dict(seconds=0.5, bytes=2.0, rss_mib=0.25),
        )
        self.assertEqual(data["rows"][-1]["duplicate_of"], "001.mp4")
        self.assertEqual(data["repeats"], 3)

    def test_failures_and_outliers_are_visible_but_excluded(self):
        for i in range(4):
            (self.root / f"{i}.mp4").write_text(str(i))
        code, data, calls = self.evaluate(
            [
                ValueError("bad decode"),
                sample(40.151, 3000),
                sample(float("nan")),
                sample(),
            ],
            "--minimum",
            "1",
            "--repeats",
            "1",
        )
        self.assertNotEqual(code, 0)
        self.assertEqual(calls, 4)
        self.assertEqual(
            [row["status"] for row in data["rows"]],
            ["failed", "unmatched", "failed", "matched"],
        )
        self.assertEqual(data["summary"]["median_ff_over_x265"]["bytes"], 2)
        self.assertEqual(data["summary"]["failed"], 2)

    def test_small_corpus_does_not_meet_default_goal(self):
        (self.root / "one.mp4").write_bytes(b"one")
        code, data, _ = self.evaluate([sample()])
        self.assertNotEqual(code, 0)
        self.assertEqual(data["summary"]["matched"], 1)

    def test_control_records_gop(self):
        (self.root / "one.mp4").write_bytes(b"one")
        code, data, _ = self.evaluate([sample()], "--minimum", "1", "--align-gop")
        self.assertEqual(code, 0)
        self.assertEqual(data["x265_keyint"], 30)

    def test_preset_defaults_to_motion_and_is_passed_through(self):
        (self.root / "one.mp4").write_bytes(b"one")
        code, data, _ = self.evaluate([sample()], "--minimum", "1")
        self.assertEqual((code, data["preset"]), (0, "motion"))
        for preset in ("balanced", "adaptive", "efficient", "dense", "dense-parallel", "archive", "lean"):
            self.report = self.root / f"{preset}.json"
            args = ["--minimum", "1", "--preset", preset]
            with patch("corpus.compare", return_value=sample()) as run:
                code = corpus.main([str(self.root), str(self.report), *args])
            self.assertEqual(code, 0)
            self.assertEqual(run.call_args.kwargs["preset"], preset)
            self.assertEqual(json.loads(self.report.read_text())["preset"], preset)

    def test_balanced_refuses_align_gop_and_unknown_preset(self):
        for extra in (
            ["--preset", "balanced", "--align-gop"],
            ["--preset", "adaptive", "--align-gop"],
            ["--preset", "efficient", "--align-gop"],
            ["--preset", "dense", "--align-gop"],
            ["--preset", "archive", "--align-gop"],
            ["--preset", "lean", "--align-gop"],
            ["--preset", "fast"],
        ):
            with self.subTest(extra=extra), self.assertRaises(SystemExit):
                corpus.main([str(self.root), str(self.report), *extra])
        with patch("sys.stderr", new_callable=io.StringIO) as stderr:
            with self.assertRaises(SystemExit):
                corpus.main(
                    [str(self.root), str(self.report), "--preset", "dense-parallel", "--align-gop"]
                )
        self.assertIn("--align-gop is only valid with --preset motion", stderr.getvalue())
        self.assertFalse(self.report.exists())

    def test_empty_and_existing_report(self):
        code, data, calls = self.evaluate([])
        self.assertNotEqual(code, 0)
        self.assertEqual(calls, 0)
        self.assertIsNone(data["summary"]["median_ff_over_x265"])
        with self.assertRaises(SystemExit):
            corpus.main([str(self.root), str(self.report)])
        self.assertEqual(data, json.loads(self.report.read_text()))

    def test_invalid_arguments(self):
        for extra in (["--repeats", "0"], ["--minimum", "-1"]):
            with self.assertRaises(SystemExit):
                corpus.main([str(self.root), str(self.report), *extra])
        self.assertFalse(self.report.exists())
