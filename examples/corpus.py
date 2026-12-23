"""Compare ff HEVC (motion, balanced, adaptive, efficient, dense, dense-parallel, archive or lean) and libx265 over a directory of CFR AVC MP4s."""

import argparse
import hashlib
import json
import math
import platform
import statistics
import subprocess
import tempfile
from pathlib import Path

from hevc_metrics import PRESETS, compare
from matched import FF, TOLERANCE

METRICS = ("seconds", "rss_mib", "bytes")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def evaluate(source, seen, repeats, align_gop, preset="motion"):
    row = {"source": source.name}
    try:
        sha = digest(source)
        row["sha256"] = sha
        if sha in seen:
            return dict(row, status="duplicate", duplicate_of=seen[sha])
        seen[sha] = source.name
        with tempfile.TemporaryDirectory() as tmp:
            result = compare(
                source, Path(tmp), repeats, align_gop=align_gop, preset=preset
            )
        for side in ("ff", "x265"):
            metrics = result[side]
            if not all(math.isfinite(metrics[k]) and metrics[k] > 0 for k in METRICS):
                raise ValueError("invalid timing, size or memory measurement")
        delta = result["ff"]["psnr"] - result["x265"]["psnr"]
        matched = abs(delta) <= TOLERANCE + 1e-10
        # A failed measurement must not make the entire report invalid JSON.
        json.dumps(result, allow_nan=False)
        return dict(
            row,
            **result,
            psnr_delta=delta,
            status="matched" if matched else "unmatched",
        )
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        return dict(row, status="failed", error=str(exc)[:500])


def summarize(rows):
    matched = [r for r in rows if r["status"] == "matched"]
    ratios = (
        {
            key: statistics.median(r["ff"][key] / r["x265"][key] for r in matched)
            for key in METRICS
        }
        if matched
        else None
    )
    return dict(
        matched=len(matched),
        unmatched=sum(r["status"] == "unmatched" for r in rows),
        failed=sum(r["status"] == "failed" for r in rows),
        duplicates=sum(r["status"] == "duplicate" for r in rows),
        median_ff_over_x265=ratios,
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument(
        "--minimum",
        type=int,
        default=100,
        help="required number of distinct, quality-matched pairs",
    )
    parser.add_argument(
        "--align-gop",
        action="store_true",
        help="set x265 to a fixed 30-frame keyframe interval like ff motion",
    )
    parser.add_argument(
        "--preset",
        choices=PRESETS,
        default="motion",
        help="ff hevc-mp4 mode to measure",
    )
    args = parser.parse_args(argv)
    if args.align_gop and args.preset != "motion":
        parser.error("--align-gop is only valid with --preset motion")
    if not args.directory.is_dir() or min(args.minimum, args.repeats) < 1:
        parser.error("expected an input directory and positive counts")
    sources = sorted(
        p
        for p in args.directory.iterdir()
        if p.suffix.lower() == ".mp4" and p.is_file()
    )
    try:
        output = args.report.open("x", encoding="utf-8")
    except OSError as exc:
        parser.error(str(exc))
    with output:
        seen = {}
        rows = []
        for source in sources:
            row = evaluate(
                source.absolute(), seen, args.repeats, args.align_gop, args.preset
            )
            rows.append(row)
            print(json.dumps(row, allow_nan=False), flush=True)
        summary = summarize(rows)
        report = dict(
            repeats=args.repeats,
            minimum=args.minimum,
            platform=platform.platform(),
            preset=args.preset,
            ff_binary=FF,
            x265_keyint=30 if args.align_gop else None,
            psnr_tolerance_db=TOLERANCE,
            summary=summary,
            rows=rows,
        )
        json.dump(report, output, allow_nan=False, indent=2)
        output.write("\n")
    print(json.dumps(summary))
    return int(bool(summary["failed"]) or summary["matched"] < args.minimum)


if __name__ == "__main__":
    raise SystemExit(main())
