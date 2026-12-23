"""Compare paired, quality-matched HEVC corpus reports."""

import math
import re
import statistics

from matched import TOLERANCE


_RATIO_METRICS = ("bytes", "seconds", "rss_mib")
_QUALITY_METRICS = ("psnr", "ssim")


def _positive_number(value):
    try:
        return type(value) in (int, float) and value > 0 and math.isfinite(value)
    except OverflowError:
        return False


def _index_report(report):
    if not isinstance(report, dict):
        raise ValueError("report must be a dictionary")
    repeats, rows = report.get("repeats"), report.get("rows")
    if type(repeats) is not int or repeats <= 0:
        raise ValueError("repeats must be a positive integer")
    if not isinstance(rows, list) or not rows:
        raise ValueError("rows must be a nonempty list")
    indexed = {}
    for row in rows:
        if not isinstance(row, dict):
            raise ValueError("row must be a dictionary")
        sha = row.get("sha256")
        if (
            not isinstance(sha, str)
            or not re.fullmatch(r"[0-9a-f]{64}", sha)
            or sha in indexed
        ):
            raise ValueError("invalid or duplicate sha256")
        if type(row.get("frames")) is not int or row["frames"] <= 0:
            raise ValueError("frames must be a positive integer")
        if row.get("status") != "matched":
            raise ValueError("row must be matched")
        for encoder in ("ff", "x265"):
            values = row.get(encoder)
            if not isinstance(values, dict) or any(
                not _positive_number(values.get(metric))
                for metric in _RATIO_METRICS + _QUALITY_METRICS
            ):
                raise ValueError(f"invalid {encoder} measurements")
            if type(values["bytes"]) is not int or values["ssim"] > 1:
                raise ValueError(f"invalid {encoder} size or SSIM")
        if abs(row["ff"]["psnr"] - row["x265"]["psnr"]) > TOLERANCE + 1e-10:
            raise ValueError("ff and x265 PSNR mismatch")
        indexed[sha] = row
    return repeats, indexed


def compare_reports(previous, current):
    """Return median paired ff changes for two raw corpus report dictionaries.

    Ratios are current / previous; quality differences are current - previous.
    Reject invalid reports or rows that cannot be paired reliably.
    """
    old_repeats, old = _index_report(previous)
    new_repeats, new = _index_report(current)
    if old_repeats != new_repeats or old.keys() != new.keys():
        raise ValueError("reports have different repeats or source hashes")
    pairs = [(old[sha], new[sha]) for sha in old]
    if any(before["frames"] != after["frames"] for before, after in pairs):
        raise ValueError("paired frame counts differ")
    try:
        ratios = {
            metric: statistics.median(
                after["ff"][metric] / before["ff"][metric] for before, after in pairs
            )
            for metric in _RATIO_METRICS
        }
        differences = {
            metric: statistics.median(
                after["ff"][metric] - before["ff"][metric] for before, after in pairs
            )
            for metric in _QUALITY_METRICS
        }
    except (OverflowError, ZeroDivisionError) as exc:
        raise ValueError("nonfinite paired change") from exc
    if not all(
        math.isfinite(value) for value in (*ratios.values(), *differences.values())
    ):
        raise ValueError("nonfinite paired change")
    smaller = sum(
        after["ff"]["bytes"] < before["ff"]["bytes"]
        and all(
            after["ff"][metric] >= before["ff"][metric] for metric in _QUALITY_METRICS
        )
        for before, after in pairs
    )
    return dict(
        count=len(pairs),
        median_ff_ratio=ratios,
        median_ff_difference=differences,
        smaller_without_quality_loss=smaller,
    )
