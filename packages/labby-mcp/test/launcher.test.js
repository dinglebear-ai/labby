"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const { once } = require("node:events");
const { spawn, spawnSync } = require("node:child_process");
const { targetFor } = require("../lib/platform");
const { version } = require("../package.json");
const { finished, listen, packageCopy, temporaryDirectory } = require("./helpers");

// Start the launcher with a shell script in place of the installed program. The
// script's first line of output is its process id.
async function launch(t, script) {
  const copy = packageCopy(temporaryDirectory(t));
  fs.mkdirSync(path.join(copy, "vendor"));
  fs.writeFileSync(path.join(copy, "vendor", "labby"), `#!/bin/sh\necho $$\n${script}\n`, { mode: 0o755 });
  const launcher = spawn(process.execPath, [path.join(copy, "bin", "labby.js"), "serve"], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  const exited = exitOf(launcher);
  const closed = finished(launcher);
  const output = [];
  launcher.stdout.on("data", (chunk) => output.push(chunk));
  await once(launcher.stdout, "data");
  const pid = Number.parseInt(output.join(""), 10);
  t.after(() => { try { process.kill(pid, "SIGKILL"); } catch { /* already gone */ } });
  return { launcher, exited, closed, pid, output: () => output.join("").split("\n").slice(1).join("\n") };
}

// "exit" and not "close": a program left behind keeps the shared output open.
function exitOf(child) {
  return new Promise((resolve) => child.on("exit", (status, signal) => resolve({ status, signal })));
}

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

for (const signal of ["SIGTERM", "SIGINT", "SIGHUP", "SIGQUIT"]) {
  test(`${signal} to the launcher alone stops the program it started`, async (t) => {
    const { launcher, exited, pid } = await launch(t, "exec sleep 60");
    launcher.kill(signal);
    assert.deepEqual(await exited, { status: null, signal });
    assert.throws(() => process.kill(pid, 0), /ESRCH/);
  });
}

test("the launcher waits for a program that shuts down on its own terms", async (t) => {
  const program = await launch(t, "trap 'sleep 0.3; echo closed; exit 3' TERM\necho ready\nwhile :; do sleep 0.05; done");
  while (!program.output().includes("ready")) await once(program.launcher.stdout, "data");
  program.launcher.kill("SIGTERM");
  assert.deepEqual(await program.exited, { status: 3, signal: null });
  await program.closed;
  assert.equal(program.output(), "ready\nclosed\n");
});

test("a program ended by a signal that Node ignores still counts as failed", async (t) => {
  const { exited } = await launch(t, "kill -PIPE $$");
  assert.deepEqual(await exited, { status: 128 + 13, signal: null });
});

test("a program that cannot start is reported", async (t) => {
  const copy = packageCopy(temporaryDirectory(t));
  fs.mkdirSync(path.join(copy, "vendor"));
  fs.writeFileSync(path.join(copy, "vendor", "labby"), "", { mode: 0o644 });
  const result = spawnSync(process.execPath, [path.join(copy, "bin", "labby.js")], { encoding: "utf8" });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /^labby: spawn .*EACCES\n$/);
});

test("a failed installation is reported and starts nothing", async (t) => {
  const port = await listen(t, http.createServer((request, response) => response.writeHead(404).end()));
  const launcher = spawn(process.execPath, [path.join(packageCopy(temporaryDirectory(t)), "bin", "labby.js"), "mcp"], {
    env: { ...process.env, LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}` },
    stdio: ["ignore", "ignore", "pipe"],
  });
  const result = await finished(launcher);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /labby: binary is not installed; postinstall may have failed\n$/);
});

test("an installer that is killed on its own is reported as a failed installation", (t) => {
  const copy = packageCopy(temporaryDirectory(t));
  fs.writeFileSync(path.join(copy, "scripts", "install.js"), 'process.kill(process.pid, "SIGKILL");');
  const result = spawnSync(process.execPath, [path.join(copy, "bin", "labby.js")], { encoding: "utf8" });
  assert.equal(result.status, 1);
  assert.equal(result.stderr, "labby: binary is not installed; postinstall may have failed\n");
});

test("a signal during the first download stops the installer as well", async (t) => {
  let requested;
  const connection = new Promise((resolve) => { requested = resolve; });
  const port = await listen(t, http.createServer((request) => requested(request.socket)));
  const launcher = spawn(process.execPath, [path.join(packageCopy(temporaryDirectory(t)), "bin", "labby.js"), "mcp"], {
    env: { ...process.env, LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}` },
    stdio: "ignore",
  });
  const exited = exitOf(launcher);
  const socket = await connection;
  const hungUp = once(socket, "close", { signal: AbortSignal.timeout(5000) });
  launcher.kill("SIGTERM");
  assert.deepEqual(await exited, { status: null, signal: "SIGTERM" });
  await hungUp;
});

test("a signal keeps labby from starting even if the installer finishes", async (t) => {
  const copy = packageCopy(temporaryDirectory(t));
  // An installer that is past the point of stopping: it installs, then ends normally.
  fs.writeFileSync(path.join(copy, "scripts", "install.js"), `
    const fs = require("node:fs");
    process.on("SIGTERM", () => {
      fs.mkdirSync(${JSON.stringify(path.join(copy, "vendor"))});
      fs.writeFileSync(${JSON.stringify(path.join(copy, "vendor", "labby"))}, "#!/bin/sh\\necho started\\n", { mode: 0o755 });
      process.exit(0);
    });
    setTimeout(() => {}, 10000);
    console.log("installing");
  `);
  const launcher = spawn(process.execPath, [path.join(copy, "bin", "labby.js"), "serve"], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stdout = "";
  launcher.stdout.on("data", (chunk) => {
    if (!stdout) launcher.kill("SIGTERM");
    stdout += chunk;
  });
  assert.equal((await finished(launcher)).signal, "SIGTERM");
  assert.equal(stdout, "installing\n");
  assert.ok(fs.existsSync(path.join(copy, "vendor", "labby")));
});
