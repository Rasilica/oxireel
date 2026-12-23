"""Run: PYTHONPATH=examples python3 -m unittest tests.test_davis (or discover)."""

import re
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

import davis


def make_zip(path, scenes, prefix="DAVIS/JPEGImages/480p"):
    with zipfile.ZipFile(path, "w") as z:
        for name, indexes in scenes.items():
            for i in indexes:
                z.writestr(f"{prefix}/{name}/{i:05d}.jpg", f"{name}-{i}".encode())
    return path


class DavisTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def test_selects_first_frames_sorted_across_archives(self):
        a = make_zip(self.tmp / "a.zip", {"zebra": range(5), "ant": range(2)})
        b = make_zip(self.tmp / "b.zip", {"mid": range(4)})
        plan = davis.plan([a, b], 3)
        self.assertEqual([s for s, _ in plan], ["ant", "mid", "zebra"])
        self.assertEqual([len(f) for _, f in plan], [2, 3, 3])
        self.assertEqual(
            [n for _, _, n in plan[2][1]],
            [f"DAVIS/JPEGImages/480p/zebra/{i:05d}.jpg" for i in range(3)],
        )

    def test_rejects_duplicate_scene_across_archives(self):
        a = make_zip(self.tmp / "a.zip", {"x": range(2)})
        b = make_zip(self.tmp / "b.zip", {"x": range(2)})
        with self.assertRaisesRegex(davis.DavisError, "duplicate"):
            davis.plan([a, b], 2)

    def test_rejects_duplicate_entry_in_archive(self):
        path = self.tmp / "d.zip"
        with zipfile.ZipFile(path, "w") as z:
            for _ in range(2):  # zipfile warns on duplicate names; that is the point
                z.writestr("JPEGImages/480p/x/00000.jpg", b"a")
        with self.assertRaisesRegex(davis.DavisError, "duplicate"):
            davis.plan([path], 1)

    def test_rejects_gap_and_missing_first_frame(self):
        gap = make_zip(self.tmp / "g.zip", {"x": [0, 1, 3]})
        with self.assertRaisesRegex(davis.DavisError, "gap"):
            davis.plan([gap], 2)
        start = make_zip(self.tmp / "s.zip", {"y": [1, 2]})
        with self.assertRaisesRegex(davis.DavisError, "gap"):
            davis.plan([start], 2)

    def test_ignores_unrelated_and_unsafe_names(self):
        path = self.tmp / "u.zip"
        with zipfile.ZipFile(path, "w") as z:
            z.writestr("Annotations/480p/x/00000.png", b"a")
            z.writestr("JPEGImages/480p/ok/00000.jpg", b"a")
            z.writestr("JPEGImages/480p/../evil/00000.jpg", b"a")
            z.writestr("JPEGImages/480p/bad name/00000.jpg", b"a")
        self.assertEqual([s for s, _ in davis.plan([path], 1)], ["ok"])

    def test_rejects_oversized_entry(self):
        path = self.tmp / "o.zip"
        with zipfile.ZipFile(path, "w") as z:
            z.writestr("JPEGImages/480p/x/00000.jpg", b"a" * 20)
        with self.assertRaisesRegex(davis.DavisError, "size"):
            davis.plan([path], 1, max_bytes=10)

    def test_rejects_no_scenes_and_bad_frames(self):
        empty = make_zip(self.tmp / "e.zip", {})
        with self.assertRaises(davis.DavisError):
            davis.plan([empty], 1)
        with self.assertRaises(davis.DavisError):
            davis.plan([empty], 0)

    def test_run_refuses_existing_output_and_writes_per_scene(self):
        a = make_zip(self.tmp / "a.zip", {"s1": range(3), "s2": range(2)})
        calls = []

        def fake_encode(frames, out):
            calls.append((len(frames), out.name))
            out.write_bytes(b"mp4")

        out = self.tmp / "out"
        self.assertEqual(davis.run(out, [a], 2, fake_encode), ["s1", "s2"])
        self.assertEqual(calls, [(2, "s1.mp4"), (2, "s2.mp4")])
        with self.assertRaisesRegex(davis.DavisError, "exists"):
            davis.run(out, [a], 2, fake_encode)

    @unittest.skipUnless(shutil.which("ffmpeg"), "needs ffmpeg")
    def test_encode_real_ffmpeg_keeps_dimensions_and_count(self):
        frames = []
        for i in range(3):
            jpg = self.tmp / f"{i}.jpg"
            subprocess.run(
                [
                    "ffmpeg",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=size=64x48:rate=1:duration=1",
                    "-frames:v",
                    "1",
                    str(jpg),
                ],
                check=True,
            )
            frames.append(jpg.read_bytes())
        out = self.tmp / "o.mp4"
        davis.encode(frames, out)
        log = subprocess.run(
            ["ffmpeg", "-nostdin", "-i", str(out), "-f", "null", "-"],
            capture_output=True,
            text=True,
            check=True,
        ).stderr
        self.assertRegex(log, r"Video: h264.*yuv420p.*64x48")
        self.assertEqual(re.findall(r"frame=\s*(\d+)", log)[-1], "3")
        self.assertNotIn("Audio:", log)
        bad = self.tmp / "bad.mp4"
        with self.assertRaises(davis.DavisError):
            davis.encode([frames[0], b"", frames[2]], bad)
        self.assertFalse(bad.exists())
        with self.assertRaisesRegex(davis.DavisError, "exists"):
            davis.encode(frames, out)


if __name__ == "__main__":
    unittest.main()
