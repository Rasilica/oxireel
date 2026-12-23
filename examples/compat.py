"""Report how many real-world files `oxireel convert` accepts. FFmpeg decodes every output in full."""

import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

SUFFIXES = {".mp4", ".mov", ".m4v", ".mkv", ".webm"}


def last_line(text):
    lines = text.strip().splitlines()
    return lines[-1][:200] if lines else "no message"


def check(oxireel, source, options):
    with tempfile.TemporaryDirectory() as tmp:
        output = Path(tmp) / "out.mp4"
        run = subprocess.run(
            [oxireel, "convert", source, output, *options], capture_output=True, text=True
        )
        if run.returncode != 0:
            return {"status": "rejected", "detail": last_line(run.stderr)}
        decode = subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-i", output, "-f", "null", "-"],
            capture_output=True,
            text=True,
        )
        if decode.returncode != 0 or decode.stderr.strip():
            return {"status": "broken", "detail": last_line(decode.stderr)}
        probe = subprocess.run([oxireel, "probe", output], capture_output=True, text=True)
        info = json.loads(probe.stdout)
        kinds = "+".join(track["codec"] for track in info["tracks"])
        return {"status": "ok", "detail": f"{info['duration_ms']}ms {kinds}"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("options", nargs="*", help="extra convert options, e.g. mute")
    parser.add_argument("--json", type=Path, help="also write the rows to this file")
    args = parser.parse_args()
    oxireel = os.environ.get("OXIREEL_BIN", "target/release/oxireel")
    sources = sorted(
        p
        for p in args.directory.rglob("*")
        if p.suffix.lower() in SUFFIXES and not p.name.startswith("._")
    )
    if not sources:
        sys.exit("no MP4, MOV or M4V files found")
    rows = [
        {"source": str(p.relative_to(args.directory)), **check(oxireel, p, args.options)}
        for p in sources
    ]
    for row in rows:
        print(f"{row['status']:<9} {row['source']:<44} {row['detail']}")
    passed = sum(row["status"] == "ok" for row in rows)
    print(f"{passed}/{len(rows)} converted ({100 * passed / len(rows):.0f}%)")
    if args.json:
        args.json.write_text(json.dumps(rows, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
