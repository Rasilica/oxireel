import json, os, sys, tempfile, unittest
sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import ff

FAKE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake_ff.sh")


class FFTest(unittest.TestCase):
    def setUp(self):
        self.log = tempfile.NamedTemporaryFile(delete=False).name
        os.environ.update(FF_BIN=FAKE, FF_ARGS_LOG=self.log)

    def tearDown(self):
        os.unlink(self.log)

    def args(self):
        return open(self.log).read().splitlines()

    def test_convert_passes_paths_verbatim_without_shell(self):
        ff.convert("in put;x.mp4", "out $(x).mp4")
        self.assertEqual(self.args(), ["convert", "in put;x.mp4", "out $(x).mp4"])

    def test_probe_returns_parsed_json(self):
        self.assertEqual(ff.probe("a.wav")["duration_ms"], 1000)
        self.assertEqual(self.args(), ["probe", "a.wav"])

    def test_accepts_path_objects(self):
        from pathlib import Path
        ff.convert(Path("a.mp4"), Path("b.mp4"))
        self.assertEqual(self.args(), ["convert", "a.mp4", "b.mp4"])

    def test_failure_raises_with_stderr(self):
        with self.assertRaisesRegex(ff.FFError, "boom"):
            ff.probe("bad.wav")
        with self.assertRaises(ff.FFError):
            ff.convert("bad.mp4", "o.mp4")

    def test_rejects_empty_paths(self):
        for call in (lambda: ff.probe(""), lambda: ff.convert("a", "")):
            with self.assertRaises(ValueError):
                call()

    def test_missing_binary_raises(self):
        os.environ["FF_BIN"] = "/nonexistent/ff"
        with self.assertRaises(ff.FFError):
            ff.probe("a.wav")


if __name__ == "__main__":
    unittest.main()
