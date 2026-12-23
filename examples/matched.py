"""CFR AVC benchmark. --motion (crf 23) and --hevc-motion (hevc-mp4 28) need
only Python 3 and ff. FF_BASE (default FF_BIN) is the reference binary. The
full suite also needs macOS /usr/bin/time and FFmpeg with libx264 and libx265.
"""
import filecmp
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

FF = os.environ.get("FF_BIN", "target/release/ff")
BASE = os.environ.get("FF_BASE", FF)
TOLERANCE = 0.15


def run(args):
    return subprocess.run(args, capture_output=True, text=True, check=True).stderr


def quality(source, output):
    graph = ("[0:v]settb=1/30,setpts=N,split[a][b];"
             "[1:v]settb=1/30,setpts=N,split[c][d];[a][c]psnr;[b][d]ssim")
    log = run(["ffmpeg", "-nostdin", "-hide_banner", "-xerror", "-i", output,
               "-i", source, "-lavfi", graph, "-an", "-f", "null", "-"])
    psnr = re.search(r"PSNR .*?average:([0-9.]+|inf)", log)
    ssim = re.search(r"SSIM .*?All:([0-9.]+|inf)", log)
    if not psnr or not ssim:
        raise ValueError("missing PSNR or SSIM summary from FFmpeg")
    return float(psnr[1]), float(ssim[1])


def reference(source, output, codec, crf):
    return ["ffmpeg", "-v", "error", "-nostdin", "-i", source, "-map", "0:v:0",
            "-map", "0:a:0?", "-c:a", "copy", "-c:v", codec, "-preset", "medium",
            "-crf", str(crf), output]


def match(source, output, codec, target):
    low, high = 0, 510
    candidates = []
    while low <= high:
        mid = (low + high) // 2
        run(reference(source, output, codec, mid / 10))
        score, _ = quality(source, output)
        output.unlink()
        candidates.append((abs(score - target), mid / 10))
        if abs(score - target) < 0.05:
            break
        if score > target:
            low = mid + 1
        else:
            high = mid - 1
    return min(candidates)[1]


def measure(label, source, output, command, target=None):
    rows = []
    for _ in range(3):
        log = run(["/usr/bin/time", "-l", *command])
        seconds = float(re.search(r"([0-9.]+) real", log)[1])
        rss = int(re.search(r"(\d+)\s+maximum resident set size", log)[1])
        rows.append((seconds, rss / 2**20, output.stat().st_size, *quality(source, output)))
        output.unlink()
    wall, memory, size, psnr, ssim = map(statistics.median, zip(*rows))
    status = ""
    if target is not None:
        status = "matched" if abs(target - psnr) <= TOLERANCE else "unmatched"
    print(f"{label} {wall:.2f}s {memory:.1f}MiB {size}B PSNR={psnr:.3f} "
          f"SSIM={ssim:.6f} {status}", flush=True)
    return psnr


def motion_benchmark(source, root, command="crf", level="23"):
    """Time the full CLI and require byte-identical MP4s across all runs."""
    baseline = root / "reference.mp4"
    output = root / "motion.mp4"
    variants = [("baseline", BASE, []), ("auto", FF, [])]
    variants.extend((f"threads={n}", FF, [str(n)]) for n in (1, 2, 3))
    times = {label: [] for label, _, _ in variants}
    for repeat in range(3):
        for label, binary, extra in (reversed(variants) if repeat % 2 else variants):
            start = time.perf_counter()
            subprocess.run([binary, command, source, output, level, "motion", *extra], check=True)
            times[label].append(time.perf_counter() - start)
            if not baseline.exists():
                output.rename(baseline)
            else:
                filecmp.clear_cache()
                if not filecmp.cmp(baseline, output, shallow=False):
                    raise RuntimeError(f"{label} differs from baseline on run {repeat + 1}")
                output.unlink()
    reference_time = statistics.median(times["baseline"])
    print(f"byte-identical MP4, {baseline.stat().st_size} bytes")
    for label, samples in times.items():
        wall = statistics.median(samples)
        print(f"{label} {wall:.3f}s {reference_time / wall:.2f}x")


def benchmark(source, root):
    out = root / "test.mp4"
    for cmd, q, mode, codec in [("crf", "23", "fast", "libx264"),
                                ("hevc-mp4", "28", "quality", "libx265")]:
        args = [cmd, source, out, q]
        baseline = measure(cmd, source, out, [BASE, *args])
        if cmd == "crf":
            measure("crf-compact", source, out, [FF, *args, "compact"], baseline)
        motion = measure(cmd + "-motion", source, out, [FF, *args, "motion"], baseline)
        motion_crf = match(source, out, codec, motion)
        measure(f"{codec}-motion-{motion_crf}", source, out,
                reference(source, out, codec, motion_crf), motion)
        target = measure(cmd + "-" + mode, source, out, [FF, *args, mode])
        crf = match(source, out, codec, target)
        measure(f"{codec}-{crf}", source, out, reference(source, out, codec, crf), target)
    out = root / "test.webm"
    measure("AV1-1", source, out, [BASE, "webm", source, out])
    measure("AV1-4", source, out, [FF, "webm", source, out, "4"])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        if len(sys.argv) == 3 and sys.argv[1] == "--motion":
            motion_benchmark(Path(sys.argv[2]).resolve(strict=True), Path(directory))
        elif len(sys.argv) == 3 and sys.argv[1] == "--hevc-motion":
            motion_benchmark(Path(sys.argv[2]).resolve(strict=True), Path(directory),
                             "hevc-mp4", "28")
        elif len(sys.argv) == 2:
            benchmark(Path(sys.argv[1]).resolve(strict=True), Path(directory))
        else:
            sys.exit("usage: matched.py [--motion | --hevc-motion] INPUT.mp4")
