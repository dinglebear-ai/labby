"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");
const { targetFor } = require("../lib/platform");
const { version } = require("../package.json");
const { finished, listen, packageCopy, temporaryDirectory } = require("./helpers");

test("the launcher installs a release and returns its exit status", async (t) => {
  const directory = temporaryDirectory(t);
  const asset = targetFor().asset;
  fs.writeFileSync(path.join(directory, "labby"), "#!/bin/sh\necho \"ran $*\"\nexit 7\n", { mode: 0o755 });
  assert.equal(spawnSync("tar", ["-czf", path.join(directory, asset), "-C", directory, "labby"]).status, 0);
  const archive = fs.readFileSync(path.join(directory, asset));
  const digest = crypto.createHash("sha256").update(archive).digest("hex");
  const port = await listen(t, http.createServer((request, response) => {
    if (request.url === `/v${version}/${asset}`) response.end(archive);
    else if (request.url === `/v${version}/${asset}.sha256`) response.end(`${digest}  ${asset}\n`);
    else response.writeHead(404).end();
  }));
  const child = spawn(process.execPath, [path.join(packageCopy(directory), "bin", "labby.js"), "one", "two"], {
    env: { ...process.env, LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}` },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stdout = "";
  child.stdout.on("data", (chunk) => { stdout += chunk; });
  const result = await finished(child);
  assert.equal(result.status, 7, result.stderr);
  assert.equal(stdout, "ran one two\n");
});

for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) {
  test(`${signal} to the launcher alone stops the program it started`, async (t) => {
    const copy = packageCopy(temporaryDirectory(t));
    const binary = path.join(copy, "vendor", "labby");
    fs.mkdirSync(path.dirname(binary));
    fs.writeFileSync(binary, "#!/bin/sh\necho $$\nexec sleep 60\n", { mode: 0o755 });
    const launcher = spawn(process.execPath, [path.join(copy, "bin", "labby.js"), "serve"], {
      stdio: ["ignore", "pipe", "pipe"], detached: true,
    });
    const ended = finished(launcher);
    const pid = Number(await new Promise((resolve) => launcher.stdout.once("data", resolve)));
    t.after(() => { try { process.kill(pid, "SIGKILL"); } catch { /* already gone */ } });
    launcher.kill(signal);
    // stdout is shared, so "close" arrives only after both processes ended.
    assert.equal((await ended).signal, signal);
    assert.throws(() => process.kill(pid, 0), /ESRCH/);
  });
}

test("the launcher waits for a program that shuts down on its own terms", async (t) => {
  const copy = packageCopy(temporaryDirectory(t));
  const binary = path.join(copy, "vendor", "labby");
  fs.mkdirSync(path.dirname(binary));
  fs.writeFileSync(binary, "#!/bin/sh\ntrap 'sleep 0.3; echo closed; exit 3' TERM\necho ready\nwhile :; do sleep 0.05; done\n", { mode: 0o755 });
  const launcher = spawn(process.execPath, [path.join(copy, "bin", "labby.js"), "serve"], { stdio: ["ignore", "pipe", "pipe"] });
  const ended = finished(launcher);
  let stdout = "";
  launcher.stdout.on("data", (chunk) => {
    if (!stdout) launcher.kill("SIGTERM");
    stdout += chunk;
  });
  assert.equal((await ended).status, 3);
  assert.equal(stdout, "ready\nclosed\n");
});

test("a signal during the first download stops the installer as well", async (t) => {
  let requested;
  const started = new Promise((resolve) => { requested = resolve; });
  const port = await listen(t, http.createServer(() => requested()));
  const copy = packageCopy(temporaryDirectory(t));
  const launcher = spawn(process.execPath, [path.join(copy, "bin", "labby.js"), "mcp"], {
    env: { ...process.env, LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}` },
    stdio: ["ignore", "ignore", "pipe"],
  });
  const ended = finished(launcher);
  await started;
  launcher.kill("SIGTERM");
  assert.equal((await ended).signal, "SIGTERM");
});
