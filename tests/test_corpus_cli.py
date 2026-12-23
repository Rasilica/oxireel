"""macOS integration test with the release binary and FFmpeg."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

FF = Path(os.environ.get("FF_BIN", "target/release/ff"))


@unittest.skipUnless(
    sys.platform == "darwin" and shutil.which("ffmpeg") and FF.is_file(),
    "requires macOS, FFmpeg and a release build",
)
class CorpusCli(unittest.TestCase):
    def test_corrupt_duplicate_and_good(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "a.mp4").write_bytes(b"bad media")
            clip = root / "b.mp4"
            subprocess.run(
                [
                    "ffmpeg",
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=160x96:rate=25",
                    "-frames:v",
                    "11",
                    "-c:v",
                    "libx264",
                    str(clip),
                ],
                check=True,
            )
            shutil.copyfile(clip, root / "copy.mp4")
            report = root / "report.json"
            cmd = [
                sys.executable,
                "-B",
                "examples/corpus.py",
                directory,
                str(report),
                "--minimum",
                "1",
                "--repeats",
                "1",
            ]
            proc = subprocess.run(cmd, text=True, capture_output=True, timeout=60)
            self.assertEqual(proc.returncode, 1, proc.stderr)
            self.assertTrue(report.exists(), proc.stderr)
            data = json.loads(report.read_text())
            bad, good, duplicate = data["rows"]
            self.assertEqual(bad["status"], "failed")
            self.assertEqual(good["frames"], 11, good)
            self.assertIn(good["status"], ("matched", "unmatched"))
            self.assertEqual(duplicate["duplicate_of"], clip.name)
            self.assertEqual(len(list(root.iterdir())), 4)
