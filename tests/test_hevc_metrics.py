import math
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

import hevc_metrics as metrics


class SearchTests(unittest.TestCase):
    def test_search_starts_at_27_and_interpolates(self):
        attempted = []

        def sample(crf):
            attempted.append(crf)
            return {"psnr": 50.0 - crf * 0.5}

        crf, result = metrics._search(35.0, sample)
        self.assertAlmostEqual(result["psnr"], 35.0, delta=0.15)
        self.assertEqual(crf, 30.0)
        self.assertEqual(attempted[0], 27.0)
        self.assertLessEqual(len(attempted), metrics.MAX_ATTEMPTS)

    def test_search_is_bounded_for_unreachable_target(self):
        attempted = []

        def sample(crf):
            attempted.append(crf)
            return {"psnr": 30.0}

        _, result = metrics._search(100.0, sample)
        self.assertEqual(result["psnr"], 30.0)
        self.assertLessEqual(len(attempted), metrics.MAX_ATTEMPTS)
        self.assertEqual(len(attempted), len(set(attempted)))

    def test_nonfinite_search_result_fails(self):
        with self.assertRaises(ValueError):
            metrics._search(30, lambda _: {"psnr": math.inf})


class ValidationTests(unittest.TestCase):
    @patch("hevc_metrics.matched.run", return_value="no summary")
    def test_missing_summary_has_explicit_failure(self, _run):
        with self.assertRaisesRegex(ValueError, "PSNR"):
            metrics.matched.quality("input", "output")

    @patch("hevc_metrics._quality", return_value=(42.0, 0.99))
    @patch("hevc_metrics.subprocess.run")
    def test_measure_rss_and_cleanup(self, run, _quality):
        import tempfile

        with tempfile.TemporaryDirectory() as root:
            output = Path(root) / "file.mp4"
            output.write_bytes(b"abc")
            run.return_value = subprocess.CompletedProcess(
                [], 0, "", "3145728 maximum resident set size"
            )
            row = metrics._measure("source", output, 32, ["ff"])
            self.assertEqual((row["bytes"], row["rss_mib"]), (3, 3.0))
            self.assertFalse(output.exists())

    @patch("hevc_metrics.subprocess.run")
    def test_count_uses_decoded_progress_and_checks_errors(self, run):
        run.return_value = subprocess.CompletedProcess(
            [], 0, "frame=32\nprogress=end\n", ""
        )
        self.assertEqual(metrics._frames(Path("clip.mp4")), 32)
        args, kwargs = run.call_args
        self.assertIn("-xerror", args[0])
        self.assertTrue(kwargs["check"])

    @patch("hevc_metrics.subprocess.run")
    def test_count_rejects_missing_or_zero_frames(self, run):
        run.return_value = subprocess.CompletedProcess(
            [], 0, "frame=0\nprogress=end\n", ""
        )
        with self.assertRaises(ValueError):
            metrics._frames(Path("clip.mp4"))

    @patch("hevc_metrics.matched.quality", return_value=(float("inf"), 0.9))
    @patch("hevc_metrics._frames", side_effect=[10, 10])
    def test_quality_must_be_finite(self, _frames, _quality):
        with self.assertRaises(ValueError):
            metrics._quality(Path("source"), Path("output"), 10)

    @patch("hevc_metrics._frames", side_effect=[9])
    def test_unequal_decoded_frames_fail(self, _frames):
        with self.assertRaises(ValueError):
            metrics._quality(Path("source"), Path("output"), 10)

    def test_repeats_must_be_positive_integer(self):
        for repeats in (0, -1, 1.5, True):
            with self.subTest(repeats=repeats), self.assertRaises(ValueError):
                metrics.compare(Path("source"), Path("root"), repeats)


class CompareTests(unittest.TestCase):
    @patch("hevc_metrics._measure")
    @patch("hevc_metrics._frames", return_value=32)
    def test_matching_uses_repeated_median_before_stopping(self, _frames, measure):
        counts = {}

        def encode(source, output, frames, args):
            score = 36.0
            if "libx265" in args:
                crf = float(args[args.index("-crf") + 1])
                counts[crf] = counts.get(crf, 0) + 1
                score = 36.151 - 0.5 * (crf - 27)
                if crf == 27 and counts[crf] == 1:
                    score = 36.149
            return dict(psnr=score, seconds=1, bytes=2, ssim=0.9, rss_mib=4)

        measure.side_effect = encode
        result = metrics.compare(Path("source"), Path("root"), 3)
        self.assertAlmostEqual(result["x265"]["psnr"], 36.0, delta=0.15)
        self.assertEqual(counts[27.0], 3)
        self.assertEqual(counts[result["crf"]], 3)
        self.assertLessEqual(len(counts), metrics.MAX_ATTEMPTS)

    @patch("hevc_metrics._measure")
    @patch("hevc_metrics._frames", return_value=32)
    def test_one_repeat_returns_selected_sample(self, _frames, measure):
        native = {
            "seconds": 2.0,
            "rss_mib": 20.0,
            "bytes": 100,
            "psnr": 36.0,
            "ssim": 0.95,
        }
        reference = {
            "seconds": 3.0,
            "rss_mib": 30.0,
            "bytes": 110,
            "psnr": 36.1,
            "ssim": 0.96,
        }
        measure.side_effect = [native, reference]
        result = metrics.compare(Path("source"), Path("root"), 1)
        self.assertEqual(
            result,
            {
                "ff": native,
                "x265": reference,
                "crf": 27.0,
                "frames": 32,
                "preset": "motion",
            },
        )
        self.assertEqual(measure.call_count, 2)
        self.assertEqual(measure.call_args_list[0].args[3][1], "hevc-mp4")
        self.assertEqual(measure.call_args_list[0].args[3][-1], "motion")
        self.assertIn("libx265", measure.call_args_list[1].args[3])
        self.assertNotIn("-x265-params", measure.call_args_list[1].args[3])
        measure.side_effect = [native, reference, reference]
        metrics.compare(Path("source"), Path("root"), 1, align_gop=True)
        self.assertIn("keyint=30:min-keyint=30:scenecut=0", measure.call_args.args[3])

    @patch("hevc_metrics._measure")
    @patch("hevc_metrics._frames", return_value=32)
    def test_balanced_preset_selects_native_mode(self, _frames, measure):
        row = dict(seconds=1.0, rss_mib=1.0, bytes=10, psnr=36.0, ssim=0.95)
        for preset in ("balanced", "adaptive", "efficient", "dense", "dense-parallel", "archive", "lean"):
            measure.reset_mock()
            measure.side_effect = [row, row]
            result = metrics.compare(Path("source"), Path("root"), 1, preset=preset)
            self.assertEqual(measure.call_args_list[0].args[3][-2:], ["28", preset])
            self.assertEqual(result["preset"], preset)

    @patch("hevc_metrics._measure")
    @patch("hevc_metrics._frames", return_value=32)
    def test_invalid_preset_and_balanced_alignment_are_rejected(self, _frames, measure):
        for kwargs in (
            {"preset": "fast"},
            {"preset": "balanced", "align_gop": True},
            {"preset": "adaptive", "align_gop": True},
            {"preset": "efficient", "align_gop": True},
            {"preset": "dense", "align_gop": True},
            {"preset": "archive", "align_gop": True},
            {"preset": "lean", "align_gop": True},
        ):
            with self.subTest(**kwargs), self.assertRaises(ValueError):
                metrics.compare(Path("source"), Path("root"), 1, **kwargs)
        with self.assertRaisesRegex(ValueError, "align_gop is only valid"):
            metrics.compare(
                Path("source"), Path("root"), 1, preset="dense-parallel", align_gop=True
            )
        measure.assert_not_called()

    @patch(
        "hevc_metrics.subprocess.run",
        side_effect=subprocess.CalledProcessError(1, "ffmpeg"),
    )
    def test_decode_failure_is_propagated(self, _run):
        with self.assertRaises(subprocess.CalledProcessError):
            metrics._frames(Path("corrupt.mp4"))


if __name__ == "__main__":
    unittest.main()
