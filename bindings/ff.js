"use strict";
// Thin wrapper over the ff CLI. Binary: $FF_BIN (default "ff"). No shell is used.
const { spawnSync } = require("node:child_process");

function run(command, ...paths) {
  for (const p of paths) {
    if (typeof p !== "string" || p === "") throw new TypeError("paths must be non-empty strings");
  }
  const r = spawnSync(process.env.FF_BIN || "ff", [command, ...paths], { encoding: "utf8" });
  if (r.error) throw r.error;
  if (r.status !== 0) throw new Error(r.stderr.trim() || `ff exited with ${r.status ?? r.signal}`);
  return r.stdout;
}

module.exports = {
  convert: (input, output) => void run("convert", input, output),
  probe: (input) => JSON.parse(run("probe", input)),
};
