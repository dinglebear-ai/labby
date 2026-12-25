#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { binaryPath } = require("../lib/platform");

const FORWARDED_SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP"];

// Run a program until it exits, and pass on signals sent to this process alone.
function run(command, args) {
  return new Promise((resolve, reject) => {
    let child;
    const forward = (signal) => child.kill(signal);
    const finish = (settle) => {
      for (const signal of FORWARDED_SIGNALS) process.removeListener(signal, forward);
      settle();
    };
    for (const signal of FORWARDED_SIGNALS) process.on(signal, forward);
    child = spawn(command, args, { stdio: "inherit" });
    child.on("error", (error) => finish(() => reject(error)));
    child.on("exit", (status, signal) => finish(() => resolve({ status, signal })));
  });
}

// End the way the child ended.
function exitLike({ status, signal }) {
  if (!signal) process.exit(status ?? 1);
  process.exitCode = 128 + os.constants.signals[signal];
  process.kill(process.pid, signal);
}

async function main() {
  const binary = binaryPath();

  if (!fs.existsSync(binary)) {
    const installer = path.resolve(__dirname, "..", "scripts", "install.js");
    const install = await run(process.execPath, [installer]);
    if (install.signal) return exitLike(install);
    if (install.status !== 0) throw new Error("binary is not installed; postinstall may have failed");
  }

  return exitLike(await run(binary, process.argv.slice(2)));
}

main().catch((error) => {
  process.stderr.write(`labby: ${error.message}\n`);
  process.exit(1);
});
