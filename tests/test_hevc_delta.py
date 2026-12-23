"""Run with PYTHONPATH=examples python3 -m unittest discover -s tests."""

from copy import deepcopy
import json
import unittest

from hevc_delta import compare_reports


def row(sha, size=100, seconds=2.0, rss=20.0, psnr=40.0, ssim=0.9):
    metrics = dict(bytes=size, seconds=seconds, rss_mib=rss, psnr=psnr, ssim=ssim)
    return dict(
        sha256=sha * 64, frames=32, status="matched", ff=metrics, x265=metrics.copy()
    )


def report(*rows):
    return dict(repeats=3, rows=list(rows))


class HevcDelta(unittest.TestCase):
    def test_reordered_pairs_medians_and_joint_improvement(self):
        previous = report(row("a"), row("b", size=200), row("c", size=400))
        current = report(
            row("c", size=800, seconds=1, rss=40, psnr=40.1, ssim=0.91),
            row("a", size=50, seconds=4, rss=10, psnr=40.1, ssim=0.91),
            row("b", size=150, seconds=3, rss=30, psnr=39.9, ssim=0.91),
        )
        result = compare_reports(previous, current)
        self.assertEqual(result["count"], 3)
        self.assertEqual(
            result["median_ff_ratio"], dict(bytes=0.75, seconds=1.5, rss_mib=1.5)
        )
        self.assertAlmostEqual(result["median_ff_difference"]["psnr"], 0.1)
        self.assertAlmostEqual(result["median_ff_difference"]["ssim"], 0.01)
        self.assertEqual(result["smaller_without_quality_loss"], 1)
        json.dumps(result, allow_nan=False)

    def test_no_quality_loss_includes_equal_quality_but_not_equal_size(self):
        previous = report(row("a"), row("b"), row("c"))
        current = report(row("a", size=99), row("b"), row("c", size=99, ssim=0.89))
        self.assertEqual(
            compare_reports(previous, current)["smaller_without_quality_loss"], 1
        )

    def test_even_median_is_of_paired_values(self):
        previous = report(row("a", size=100), row("b", size=1000))
        current = report(row("a", size=200), row("b", size=500))
        self.assertEqual(
            compare_reports(previous, current)["median_ff_ratio"]["bytes"], 1.25
        )

    def test_invalid_reports_raise_value_error(self):
        base = report(row("a"), row("b"))
        cases = []

        def invalid(label, change):
            data = deepcopy(base)
            change(data)
            cases.append((label, data))

        invalid("missing rows", lambda d: d.pop("rows"))
        invalid("empty", lambda d: d.update(rows=[]))
        invalid("missing repeats", lambda d: d.pop("repeats"))
        invalid("zero repeats", lambda d: d.update(repeats=0))
        invalid("fractional repeats", lambda d: d.update(repeats=1.5))
        invalid("different repeats", lambda d: d.update(repeats=2))
        invalid("missing hash", lambda d: d["rows"][0].pop("sha256"))
        invalid("empty hash", lambda d: d["rows"][0].update(sha256=""))
        invalid("duplicate hash", lambda d: d["rows"][1].update(sha256="a" * 64))
        invalid("different hash", lambda d: d["rows"][1].update(sha256="c" * 64))
        invalid("missing frames", lambda d: d["rows"][0].pop("frames"))
        invalid("different frames", lambda d: d["rows"][0].update(frames=31))
        invalid("zero frames", lambda d: d["rows"][0].update(frames=0))
        invalid("unmatched", lambda d: d["rows"][0].update(status="unmatched"))
        invalid("missing status", lambda d: d["rows"][0].pop("status"))
        invalid("missing encoder", lambda d: d["rows"][0].pop("x265"))
        for encoder in ("ff", "x265"):
            for metric in ("bytes", "seconds", "rss_mib", "psnr", "ssim"):
                for value in (0, -1, float("nan"), float("inf"), None, True):
                    invalid(
                        f"{encoder}.{metric}={value}",
                        lambda d, e=encoder, m=metric, v=value: d["rows"][0][e].update(
                            {m: v}
                        ),
                    )
                invalid(
                    f"missing {encoder}.{metric}",
                    lambda d, e=encoder, m=metric: d["rows"][0][e].pop(m),
                )
        invalid("PSNR mismatch", lambda d: d["rows"][0]["ff"].update(psnr=40.151))
        for label, bad in cases:
            for previous, current in ((base, bad), (bad, base)):
                with self.subTest(case=label, previous_is_bad=previous is bad):
                    with self.assertRaises(ValueError):
                        compare_reports(previous, current)

    def test_matching_invalid_data_cannot_pass_as_a_valid_pair(self):
        for invalid in (row("z"), row("ab"), row("a", size=1.5), row("a", ssim=1.01)):
            with self.subTest(row=invalid), self.assertRaises(ValueError):
                compare_reports(report(invalid), report(invalid))

    def test_psnr_tolerance_boundary(self):
        data = report(row("a"))
        data["rows"][0]["ff"]["psnr"] = 40.15
        self.assertEqual(compare_reports(data, data)["count"], 1)


if __name__ == "__main__":
    unittest.main()
