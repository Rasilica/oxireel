"""Normalize DAVIS 480p JPEG sequences into one silent 25fps AVC MP4 per scene.

Usage: davis.py OUTPUT_DIR TRAIN.zip DEV.zip [--frames 32]
Needs Python 3 and FFmpeg with libx264. OUTPUT_DIR must not exist.
"""

import argparse
from contextlib import ExitStack
import re
import subprocess
import sys
import zipfile
from pathlib import Path

ENTRY = re.compile(r"^(?:[^/\\]+/)*JPEGImages/480p/([A-Za-z0-9_-]+)/(\d{5})\.jpg$")
MAX_FRAME_BYTES = 16 << 20
FPS = 25


class DavisError(Exception):
    pass


def scan(archives, max_bytes):
    """scene -> {index: (archive, size, name)}; fails on duplicates."""
    scenes = {}
    for archive in archives:
        with zipfile.ZipFile(archive) as z:
            for info in z.infolist():
                m = ENTRY.match(info.filename)
                if not m:
                    continue
                scene, index = m[1], int(m[2])
                if info.file_size > max_bytes:
                    raise DavisError(
                        f"{info.filename}: size {info.file_size} over {max_bytes}"
                    )
                frames = scenes.setdefault(scene, {})
                if index in frames:
                    raise DavisError(
                        f"duplicate frame {scene}/{index:05d} in {archive}"
                    )
                if frames and next(iter(frames.values()))[0] != archive:
                    raise DavisError(f"duplicate sequence {scene} across archives")
                frames[index] = (archive, info.file_size, info.filename)
    return scenes


def plan(archives, frames, max_bytes=MAX_FRAME_BYTES):
    """Sorted [(scene, [(archive, size, name)])] with the first min(frames, available)."""
    if frames < 1:
        raise DavisError("--frames must be positive")
    scenes = scan(archives, max_bytes)
    if not scenes:
        raise DavisError("no JPEGImages/480p sequences found")
    result = []
    for scene in sorted(scenes):
        indexes = sorted(scenes[scene])
        if indexes != list(range(len(indexes))):
            raise DavisError(
                f"gap in {scene}: indexes do not start at 0 and run contiguously"
            )
        result.append((scene, [scenes[scene][i] for i in indexes[:frames]]))
    return result


def encode(frames, out):
    """Encode JPEG bytes to limited-range AVC yuv420p; pad (never resize) odd dimensions."""
    if out.exists():
        raise DavisError(f"{out} exists")
    cmd = [
        "ffmpeg",
        "-v",
        "error",
        "-nostdin",
        "-xerror",
        "-progress",
        "pipe:1",
        "-n",
        "-threads",
        "1",
        "-f",
        "image2pipe",
        "-framerate",
        str(FPS),
        "-c:v",
        "mjpeg",
        "-i",
        "-",
        "-vf",
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=in_range=full:out_range=limited,format=yuv420p",
        "-an",
        "-c:v",
        "libx264",
        "-preset",
        "fast",
        "-crf",
        "18",
        "-pix_fmt",
        "yuv420p",
        "-r",
        str(FPS),
        str(out),
    ]
    done = subprocess.run(cmd, input=b"".join(frames), capture_output=True)
    counts = re.findall(rb"^frame=\s*(\d+)$", done.stdout, re.MULTILINE)
    if done.returncode or not counts or int(counts[-1]) != len(frames):
        out.unlink(missing_ok=True)
        reason = done.stderr.decode(errors="replace") or "frame count mismatch"
        raise DavisError(f"ffmpeg failed for {out.name}: {reason}")


def run(output, archives, frames, encoder=encode):
    selected = plan(archives, frames)
    output = Path(output)
    try:
        output.mkdir(parents=True)
    except FileExistsError:
        raise DavisError(f"{output} exists") from None
    with ExitStack() as stack:
        handles = {
            path: stack.enter_context(zipfile.ZipFile(path)) for path in archives
        }
        for scene, entries in selected:
            if sum(size for _, size, _ in entries) > 128 << 20:
                raise DavisError(f"selected frames exceed 128 MiB for {scene}")
            data = [handles[path].read(name) for path, _, name in entries]
            encoder(data, output / f"{scene}.mp4")
    return [scene for scene, _ in selected]


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("output")
    p.add_argument("archives", nargs="+", type=Path)
    p.add_argument("--frames", type=int, default=32)
    args = p.parse_args(argv)
    try:
        scenes = run(args.output, args.archives, args.frames)
    except (DavisError, zipfile.BadZipFile, OSError) as e:
        print(f"davis: {e}", file=sys.stderr)
        return 1
    print(f"wrote {len(scenes)} clips to {args.output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
