#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { binaryPath } = require("../lib/platform");

const FORWARDED_SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP", "SIGQUIT"];

let child;
let received;

// Registered once, before the first program starts, so that a signal arriving
// while the installer ends and labby begins is never lost.
for (const signal of FORWARDED_SIGNALS) {
  process.on(signal, () => {
    received ??= signal;
    child.kill(signal);
  });
}

function run(command, args) {
  return new Promise((resolve, reject) => {
    child = spawn(command, args, { stdio: "inherit" });
    child.on("error", reject);
    child.on("exit", (status, signal) => resolve({ status, signal }));
  });
}

// End the way the child ended.
function exitLike({ status, signal }) {
  if (!signal) process.exit(status ?? 1);
  // Node ignores some signals, such as SIGPIPE, and then ends with this status.
  process.exitCode = 128 + os.constants.signals[signal];
  for (const forwarded of FORWARDED_SIGNALS) process.removeAllListeners(forwarded);
  process.kill(process.pid, signal);
}

async function main() {
  const binary = binaryPath();

  if (!fs.existsSync(binary)) {
    const installer = path.resolve(__dirname, "..", "scripts", "install.js");
    const install = await run(process.execPath, [installer]);
    // Asked to stop: do not start labby, even if the installer finished anyway.
    if (received) return exitLike({ signal: received });
    if (install.status !== 0) throw new Error("binary is not installed; postinstall may have failed");
  }

  return exitLike(await run(binary, process.argv.slice(2)));
}

main().catch((error) => {
  process.stderr.write(`labby: ${error.message}\n`);
  process.exit(1);
});
