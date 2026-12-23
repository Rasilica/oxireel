"""Measure native HEVC against a PSNR-matched libx265 encode on macOS."""

import math
import re
import statistics
import subprocess
import time
from pathlib import Path

import matched

MAX_ATTEMPTS = 12
PRESETS = ("motion", "balanced", "adaptive", "efficient", "dense", "dense-parallel", "archive", "lean")
_FIELDS = ("seconds", "rss_mib", "bytes", "psnr", "ssim")


def _frames(path):
    result = subprocess.run(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-err_detect",
            "explode",
            "-i",
            str(path),
            "-map",
            "0:v:0",
            "-an",
            "-vsync",
            "0",
            "-progress",
            "pipe:1",
            "-f",
            "null",
            "-",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    values = re.findall(r"^frame=\s*(\d+)\s*$", result.stdout, re.MULTILINE)
    if not values or int(values[-1]) <= 0:
        raise ValueError(f"no decoded video frames: {path}")
    return int(values[-1])


def _quality(source, output, frames):
    if _frames(output) != frames:
        raise ValueError(f"decoded frame count differs from source: {output}")
    psnr, ssim = matched.quality(source, output)
    if not math.isfinite(psnr) or not math.isfinite(ssim):
        raise ValueError(f"non-finite quality metric: {output}")
    return psnr, ssim


def _measure(source, output, frames, command):
    try:
        start = time.perf_counter()
        result = subprocess.run(
            ["/usr/bin/time", "-l", *map(str, command)],
            capture_output=True,
            text=True,
            check=True,
        )
        seconds = time.perf_counter() - start
        rss = re.search(r"(\d+)\s+maximum resident set size", result.stderr)
        if rss is None:
            raise ValueError("missing maximum resident set size from /usr/bin/time")
        psnr, ssim = _quality(source, output, frames)
        row = {
            "seconds": seconds,
            "rss_mib": int(rss[1]) / 2**20,
            "bytes": output.stat().st_size,
            "psnr": psnr,
            "ssim": ssim,
        }
        if any(not math.isfinite(row[key]) or row[key] < 0 for key in _FIELDS):
            raise ValueError("invalid measurement")
        if not row["seconds"] or not row["rss_mib"] or not row["bytes"]:
            raise ValueError("empty measurement")
        return row
    finally:
        output.unlink(missing_ok=True)


def _search(target, sample):
    """Search CRFs in tenths, retaining the closest measured candidate."""
    if not math.isfinite(target):
        raise ValueError("non-finite target PSNR")
    candidates = {}
    trial = 270
    step = 40
    for _ in range(MAX_ATTEMPTS):
        row = sample(trial / 10)
        score = row["psnr"]
        if not math.isfinite(score):
            raise ValueError("non-finite candidate PSNR")
        candidates[trial] = row
        if abs(score - target) <= matched.TOLERANCE:
            break
        above = [x for x in candidates if candidates[x]["psnr"] > target]
        below = [x for x in candidates if candidates[x]["psnr"] < target]
        brackets = [(a, b) for a in above for b in below if a < b]
        if brackets:
            lo, hi = min(brackets, key=lambda pair: pair[1] - pair[0])
            if hi - lo <= 1:
                break
            high_score, low_score = candidates[lo]["psnr"], candidates[hi]["psnr"]
            trial = round(
                lo + (hi - lo) * (high_score - target) / (high_score - low_score)
            )
            trial = max(lo + 1, min(hi - 1, trial))
            if trial in candidates:
                available = [x for x in range(lo + 1, hi) if x not in candidates]
                if not available:
                    break
                trial = min(available, key=lambda x: abs(x - trial))
        else:
            direction = 1 if score > target else -1
            next_trial = max(0, min(510, trial + direction * step))
            step *= 2
            if next_trial in candidates:
                break
            trial = next_trial
    best = min(candidates, key=lambda x: (abs(candidates[x]["psnr"] - target), x))
    return best / 10, candidates[best]


def _median(rows):
    return {key: statistics.median(row[key] for row in rows) for key in _FIELDS}


def compare(
    source: Path, root: Path, repeats: int, *, align_gop=False, preset="motion"
) -> dict:
    if isinstance(repeats, bool) or not isinstance(repeats, int) or repeats < 1:
        raise ValueError("repeats must be a positive integer")
    if preset not in PRESETS:
        raise ValueError(f"preset must be one of {PRESETS}")
    if align_gop and preset != "motion":
        raise ValueError("align_gop is only valid with the motion preset")
    source, root = Path(source), Path(root)
    frames = _frames(source)
    native_output = root / "native.mp4"
    reference_output = root / "x265.mp4"
    native_command = [matched.FF, "hevc-mp4", source, native_output, "28", preset]
    native = _median(
        [
            _measure(source, native_output, frames, native_command)
            for _ in range(repeats)
        ]
    )

    def sample(crf):
        command = matched.reference(source, reference_output, "libx265", crf)
        if align_gop:
            command[-1:-1] = ["-x265-params", "keyint=30:min-keyint=30:scenecut=0"]
        return _measure(source, reference_output, frames, command)

    confirmed = set()

    def measure_repeats(crf, first):
        return _median([first] + [sample(crf) for _ in range(repeats - 1)])

    def candidate(crf):
        first = sample(crf)
        if abs(first["psnr"] - native["psnr"]) > matched.TOLERANCE:
            return first
        # Small x265 run-to-run variations can move the median outside
        # the tolerance. Feed it back into the search before accepting.
        confirmed.add(crf)
        return measure_repeats(crf, first)

    crf, reference = _search(native["psnr"], candidate)
    if crf not in confirmed:
        reference = measure_repeats(crf, reference)
    return {
        "ff": native,
        "x265": reference,
        "crf": crf,
        "frames": frames,
        "preset": preset,
    }
