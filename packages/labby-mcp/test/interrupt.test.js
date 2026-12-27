"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const { setTimeout: delay } = require("node:timers/promises");
const { spawn, spawnSync } = require("node:child_process");
const { targetFor } = require("../lib/platform");
const { finished, listen, packageCopy, temporaryDirectory } = require("./helpers");

const SIGNALS = ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"];
const options = { timeout: 60_000 };
const asset = targetFor().asset;

async function until(t, child, condition) {
  for (;;) {
    const value = condition();
    if (value) return value;
    assert.equal(child.exitCode ?? child.signalCode, null, "the installer ended too early");
    await delay(10, undefined, { signal: t.signal });
  }
}

// Start an installation of v2.0.0 over v1.0.0. Its download stalls when `stall`
// is set; otherwise its extraction waits until `release` is called.
async function start(t, { stall = false } = {}) {
  const directory = temporaryDirectory(t);
  const scratch = path.join(directory, "scratch"), programs = path.join(directory, "programs");
  const extracting = path.join(directory, "extracting"), released = path.join(directory, "released");
  const copy = packageCopy(directory), vendor = path.join(copy, "vendor");
  for (const folder of [scratch, programs, vendor]) fs.mkdirSync(folder);
  fs.writeFileSync(path.join(vendor, "labby"), "previous binary");
  fs.writeFileSync(path.join(vendor, ".labby-release-version"), "v1.0.0\n");
  fs.writeFileSync(path.join(directory, "labby"), "new binary");
  assert.equal(spawnSync("tar", ["-czf", path.join(directory, asset), "-C", directory, "labby"]).status, 0);
  const archive = fs.readFileSync(path.join(directory, asset));
  const digest = crypto.createHash("sha256").update(archive).digest("hex");
  fs.writeFileSync(path.join(programs, "tar"), `#!/bin/sh
: > '${extracting}'
while [ ! -e '${released}' ]; do sleep 0.02; done
PATH='${process.env.PATH}' exec tar "$@"
`, { mode: 0o755 });

  const port = await listen(t, http.createServer((request, response) => {
    if (stall) response.writeHead(200, { "content-length": "1000" }).write("partial archive");
    else response.end(request.url.endsWith(asset) ? archive : `${digest}  ${asset}\n`);
  }));
  const child = spawn(process.execPath, [path.join(copy, "scripts", "install.js")], {
    // Its own process group, so that a test can signal it as a terminal does.
    detached: true,
    env: {
      HOME: directory, LABBY_HOME: directory, TMPDIR: scratch, PATH: `${programs}${path.delimiter}${process.env.PATH}`,
      LABBY_VERSION: "v2.0.0", LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}`,
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  const exited = finished(child);
  t.after(() => { try { process.kill(-child.pid, "SIGKILL"); } catch { /* already gone */ } });

  const partial = () => {
    const [temp] = fs.readdirSync(scratch);
    const file = temp && path.join(scratch, temp, asset);
    return file && fs.statSync(file, { throwIfNoEntry: false })?.size > 0 && path.dirname(file);
  };
  return {
    child,
    release: () => fs.writeFileSync(released, ""),
    // The temporary folder, once part of the archive is on disk.
    temporary: stall ? await until(t, child, partial) : undefined,
    extracting: stall || await until(t, child, () => fs.existsSync(extracting)),
    stagingFolders: () => fs.readdirSync(copy).filter((name) => name.startsWith(".labby-install-")),
    async endedBy(signal) {
      const result = await exited;
      assert.equal(result.signal, signal, `status ${result.status}: ${result.stderr}`);
      assert.deepEqual(fs.readdirSync(scratch), [], "a temporary download folder is left");
      assert.deepEqual(fs.readdirSync(copy).sort(), ["bin", "lib", "package.json", "scripts", "vendor"]);
      assert.equal(fs.readFileSync(path.join(vendor, "labby"), "utf8"), "previous binary");
      assert.equal(fs.readFileSync(path.join(vendor, ".labby-release-version"), "utf8"), "v1.0.0\n");
    },
  };
}

for (const signal of SIGNALS) {
  test(`${signal} during the download removes the partial archive`, options, async (t) => {
    const install = await start(t, { stall: true });
    install.child.kill(signal);
    await install.endedBy(signal);
  });

  test(`${signal} during extraction keeps the existing installation`, options, async (t) => {
    const install = await start(t);
    assert.equal(install.stagingFolders().length, 1);
    install.child.kill(signal);
    install.release();
    await install.endedBy(signal);
  });
}

test("Ctrl-C during extraction ends the installer by that signal, not with the extraction's error", options, async (t) => {
  const install = await start(t);
  process.kill(-install.child.pid, "SIGINT");
  await install.endedBy("SIGINT");
});

test("a second signal does not cut the cleanup short", options, async (t) => {
  const install = await start(t, { stall: true });
  // Enough files for the removal to be under way when the second signal comes.
  const files = 5000;
  for (let file = 0; file < files; file += 1) fs.writeFileSync(path.join(install.temporary, String(file)), "");
  install.child.kill("SIGINT");
  const left = () => { try { return fs.readdirSync(install.temporary).length; } catch { return 0; } };
  while (left() > files) { /* the removal has not started */ }
  install.child.kill("SIGTERM");
  await install.endedBy("SIGINT");
});
