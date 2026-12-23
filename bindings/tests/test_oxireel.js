"use strict";
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const oxireel = require("../oxireel.js");

const log = path.join(os.tmpdir(), `oxireel-js-${process.pid}.log`);
process.env.OXIREEL_BIN = path.join(__dirname, "fake_oxireel.sh");
process.env.OXIREEL_ARGS_LOG = log;
const args = () => fs.readFileSync(log, "utf8").split("\n").slice(0, -1);

test("convert passes paths verbatim without shell", () => {
  oxireel.convert("in put;x.mp4", "out $(x).mp4");
  assert.deepStrictEqual(args(), ["convert", "in put;x.mp4", "out $(x).mp4"]);
});

test("probe returns parsed json", () => {
  assert.strictEqual(oxireel.probe("a.wav").duration_ms, 1000);
  assert.deepStrictEqual(args(), ["probe", "a.wav"]);
});

test("failure throws with stderr", () => {
  assert.throws(() => oxireel.probe("bad.wav"), /boom/);
  assert.throws(() => oxireel.convert("bad.mp4", "o.mp4"), /boom/);
});

test("rejects empty or non-string paths", () => {
  assert.throws(() => oxireel.probe(""), TypeError);
  assert.throws(() => oxireel.convert("a", 5), TypeError);
});

test("missing binary throws", () => {
  const saved = process.env.OXIREEL_BIN;
  process.env.OXIREEL_BIN = "/nonexistent/oxireel";
  assert.throws(() => oxireel.probe("a.wav"), /ENOENT/);
  process.env.OXIREEL_BIN = saved;
});

test.after(() => fs.rmSync(log, { force: true }));
