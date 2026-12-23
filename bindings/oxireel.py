"""Thin wrapper over the oxireel CLI. Binary: $OXIREEL_BIN (default "oxireel"). No shell is used."""
import json
import os
import subprocess


class OxireelError(RuntimeError):
    pass


def _run(*paths):
    args = [os.fspath(p) for p in paths[1:]]
    if not all(args):
        raise ValueError("paths must be non-empty")
    try:
        done = subprocess.run(
            [os.environ.get("OXIREEL_BIN", "oxireel"), paths[0], *args],
            capture_output=True, text=True,
        )
    except OSError as e:
        raise OxireelError(str(e)) from e
    if done.returncode:
        raise OxireelError(done.stderr.strip() or f"oxireel exited with {done.returncode}")
    return done.stdout


def convert(input, output):
    _run("convert", input, output)


def probe(input):
    return json.loads(_run("probe", input))
