"use strict";
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const ff = require("../ff.js");

const log = path.join(os.tmpdir(), `ff-js-${process.pid}.log`);
process.env.FF_BIN = path.join(__dirname, "fake_ff.sh");
process.env.FF_ARGS_LOG = log;
const args = () => fs.readFileSync(log, "utf8").split("\n").slice(0, -1);

test("convert passes paths verbatim without shell", () => {
  ff.convert("in put;x.mp4", "out $(x).mp4");
  assert.deepStrictEqual(args(), ["convert", "in put;x.mp4", "out $(x).mp4"]);
});

test("probe returns parsed json", () => {
  assert.strictEqual(ff.probe("a.wav").duration_ms, 1000);
  assert.deepStrictEqual(args(), ["probe", "a.wav"]);
});

test("failure throws with stderr", () => {
  assert.throws(() => ff.probe("bad.wav"), /boom/);
  assert.throws(() => ff.convert("bad.mp4", "o.mp4"), /boom/);
});

test("rejects empty or non-string paths", () => {
  assert.throws(() => ff.probe(""), TypeError);
  assert.throws(() => ff.convert("a", 5), TypeError);
});

test("missing binary throws", () => {
  const saved = process.env.FF_BIN;
  process.env.FF_BIN = "/nonexistent/ff";
  assert.throws(() => ff.probe("a.wav"), /ENOENT/);
  process.env.FF_BIN = saved;
});

test.after(() => fs.rmSync(log, { force: true }));
