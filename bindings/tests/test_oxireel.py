import json, os, sys, tempfile, unittest
sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import oxireel

FAKE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake_oxireel.sh")


class FFTest(unittest.TestCase):
    def setUp(self):
        self.log = tempfile.NamedTemporaryFile(delete=False).name
        os.environ.update(OXIREEL_BIN=FAKE, OXIREEL_ARGS_LOG=self.log)

    def tearDown(self):
        os.unlink(self.log)

    def args(self):
        return open(self.log).read().splitlines()

    def test_convert_passes_paths_verbatim_without_shell(self):
        oxireel.convert("in put;x.mp4", "out $(x).mp4")
        self.assertEqual(self.args(), ["convert", "in put;x.mp4", "out $(x).mp4"])

    def test_probe_returns_parsed_json(self):
        self.assertEqual(oxireel.probe("a.wav")["duration_ms"], 1000)
        self.assertEqual(self.args(), ["probe", "a.wav"])

    def test_accepts_path_objects(self):
        from pathlib import Path
        oxireel.convert(Path("a.mp4"), Path("b.mp4"))
        self.assertEqual(self.args(), ["convert", "a.mp4", "b.mp4"])

    def test_failure_raises_with_stderr(self):
        with self.assertRaisesRegex(oxireel.OxireelError, "boom"):
            oxireel.probe("bad.wav")
        with self.assertRaises(oxireel.OxireelError):
            oxireel.convert("bad.mp4", "o.mp4")

    def test_rejects_empty_paths(self):
        for call in (lambda: oxireel.probe(""), lambda: oxireel.convert("a", "")):
            with self.assertRaises(ValueError):
                call()

    def test_missing_binary_raises(self):
        os.environ["OXIREEL_BIN"] = "/nonexistent/oxireel"
        with self.assertRaises(oxireel.OxireelError):
            oxireel.probe("a.wav")


if __name__ == "__main__":
    unittest.main()
