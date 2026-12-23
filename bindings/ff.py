"""Thin wrapper over the ff CLI. Binary: $FF_BIN (default "ff"). No shell is used."""
import json
import os
import subprocess


class FFError(RuntimeError):
    pass


def _run(*paths):
    args = [os.fspath(p) for p in paths[1:]]
    if not all(args):
        raise ValueError("paths must be non-empty")
    try:
        done = subprocess.run(
            [os.environ.get("FF_BIN", "ff"), paths[0], *args],
            capture_output=True, text=True,
        )
    except OSError as e:
        raise FFError(str(e)) from e
    if done.returncode:
        raise FFError(done.stderr.strip() or f"ff exited with {done.returncode}")
    return done.stdout


def convert(input, output):
    _run("convert", input, output)


def probe(input):
    return json.loads(_run("probe", input))
