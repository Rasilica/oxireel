"""Paired wall-clock speed benchmark of two ff binaries on one HEVC input.

Usage: python3 examples/hevc_speed.py OLD NEW INPUT --preset archive|dense-parallel|lean
"""

import argparse
import hashlib
import json
import math
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PRESETS = ("archive", "dense-parallel", "lean")
TIME_BINARY = "/usr/bin/time"
RSS_PATTERN = re.compile(r"(\d+)\s+maximum resident set size")


def summarize(old, new):
    """Return median seconds of each version and the median paired old/new ratio."""
    if not old or len(old) != len(new):
        raise ValueError("old and new need the same nonzero number of samples")
    if any(
        type(v) not in (int, float) or not math.isfinite(v) or v <= 0
        for v in (*old, *new)
    ):
        raise ValueError("seconds must be positive finite numbers")
    return {
        "old_seconds": statistics.median(old),
        "new_seconds": statistics.median(new),
        "speedup": statistics.median(o / n for o, n in zip(old, new)),
    }


def digest(path):
    sha = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            sha.update(chunk)
    return sha.hexdigest()


def parse_rss_mib(stderr):
    """macOS `time -l` reports bytes; return MiB or None when absent."""
    match = RSS_PATTERN.search(stderr)
    return int(match[1]) / 2**20 if match else None


def run_once(binary, preset, qp, source, output):
    command = [binary, "hevc-mp4", source, output, str(qp), preset]
    measure_rss = sys.platform == "darwin" and os.access(TIME_BINARY, os.X_OK)
    if measure_rss:
        command = [TIME_BINARY, "-l", *command]
    start = time.perf_counter()
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    seconds = time.perf_counter() - start
    if result.returncode:
        raise RuntimeError(
            f"{binary} exited {result.returncode}: {result.stderr[-300:]}"
        )
    if not os.path.isfile(output) or os.path.getsize(output) == 0:
        raise RuntimeError(f"{binary} produced an empty or missing output")
    rss = parse_rss_mib(result.stderr) if measure_rss else None
    return seconds, rss, digest(output), os.path.getsize(output)


def benchmark(old, new, source, preset, qp, repeats):
    binaries = {"old": old, "new": new}
    seconds = {"old": [], "new": []}
    rss = {"old": [], "new": []}
    outputs = set()
    with tempfile.TemporaryDirectory(prefix="hevc-speed-") as tmp:
        for index in range(repeats):
            # Alternate order so warm-up and thermal drift hit both versions equally.
            for version in ("old", "new") if index % 2 == 0 else ("new", "old"):
                output = os.path.join(tmp, f"{version}-{index}.mp4")
                elapsed, peak, sha, size = run_once(
                    binaries[version], preset, qp, source, output
                )
                seconds[version].append(elapsed)
                rss[version].append(peak)
                outputs.add((sha, size))
                if len(outputs) > 1:
                    raise RuntimeError(f"{version} run {index} output differs")
                os.unlink(output)
    ((sha, size),) = outputs
    has_rss = all(v is not None for runs in rss.values() for v in runs)
    return {
        "preset": preset,
        "qp": qp,
        "repeats": repeats,
        "input": {"path": source, "sha256": digest(source)},
        "old": {"path": old, "sha256": digest(old)},
        "new": {"path": new, "sha256": digest(new)},
        "output": {"sha256": sha, "bytes": size},
        "seconds": seconds,
        "rss_mib": rss if has_rss else None,
        **summarize(seconds["old"], seconds["new"]),
        **(
            {
                "old_rss_mib": statistics.median(rss["old"]),
                "new_rss_mib": statistics.median(rss["new"]),
            }
            if has_rss
            else {"old_rss_mib": None, "new_rss_mib": None}
        ),
    }


def positive_int(text):
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old")
    parser.add_argument("new")
    parser.add_argument("input")
    parser.add_argument("--preset", choices=PRESETS, required=True)
    parser.add_argument("--repeats", type=positive_int, default=3)
    parser.add_argument(
        "--qp", type=int, choices=range(52), metavar="0..51", default=28
    )
    args = parser.parse_args(argv)
    for binary in (args.old, args.new):
        if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
            parser.error(f"not an executable file: {binary}")
    if not os.path.isfile(args.input):
        parser.error(f"not a file: {args.input}")
    try:
        report = benchmark(
            str(Path(args.old).absolute()),
            str(Path(args.new).absolute()),
            str(Path(args.input).absolute()),
            args.preset,
            args.qp,
            args.repeats,
        )
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(report, allow_nan=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
