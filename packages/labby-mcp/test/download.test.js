"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const net = require("node:net");
const path = require("node:path");
const { setTimeout: delay } = require("node:timers/promises");
const { spawn, spawnSync } = require("node:child_process");
const { download, extract, redirectTarget } = require("../scripts/install");
const { targetFor } = require("../lib/platform");
const { finished, listen, packageCopy, temporaryDirectory } = require("./helpers");

test("follows relative redirects and stops after five", async (t) => {
  const requests = [];
  const port = await listen(t, http.createServer((request, response) => {
    requests.push(request.url);
    const hop = Number(/^\/hop\/(\d+)$/.exec(request.url)?.[1]);
    if (request.url === "/loop") response.writeHead(302, { location: "/loop" }).end();
    else if (request.url === "/nowhere") response.writeHead(302).end();
    else if (hop) response.writeHead([301, 302, 303, 307, 308][hop - 1] ?? 302, { location: `../hop/${hop - 1}` }).end();
    else response.end("content");
  }));
  const file = path.join(temporaryDirectory(t), "file");
  await download(`http://127.0.0.1:${port}/hop/5`, file);
  assert.equal(fs.readFileSync(file, "utf8"), "content");
  await assert.rejects(download(`http://127.0.0.1:${port}/hop/6`, file), /too many redirects/);
  requests.length = 0;
  await assert.rejects(download(`http://127.0.0.1:${port}/loop`, file), /too many redirects/);
  assert.equal(requests.length, 6);
  await assert.rejects(download(`http://127.0.0.1:${port}/nowhere`, file), /without a location/);
  await assert.rejects(download("ftp://127.0.0.1/file", file), /unsupported download address/);
});

test("a redirect may move to HTTPS but never away from it", () => {
  const to = (current, location) => redirectTarget(new URL(current), location, 0).href;
  assert.equal(to("http://a.test/x", "http://b.test/y"), "http://b.test/y");
  assert.equal(to("http://a.test/x", "https://b.test/y"), "https://b.test/y");
  assert.equal(to("https://a.test/x", "https://b.test/y"), "https://b.test/y");
  assert.equal(to("https://a.test/x", "//b.test/y"), "https://b.test/y");
  for (const location of ["http://a.test/y", "HTTP://b.test/y", "ftp://b.test/y", "file:///y"]) {
    assert.throws(() => to("https://a.test/x", location), /refusing a redirect from HTTPS to (http|ftp|file):/);
  }
  // Messages carry neither credentials nor query strings.
  assert.throws(() => to("https://user:secret@a.test/x?signature=1", "http://["),
    { message: "redirect to an invalid address from https://a.test/x" });
});

test("an HTTPS download never continues over HTTP", async (t) => {
  const directory = temporaryDirectory(t);
  const key = path.join(directory, "key.pem"), cert = path.join(directory, "cert.pem");
  const generated = spawnSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost", "-keyout", key, "-out", cert]);
  if (generated.status !== 0) return t.skip("openssl is not available");
  const plainRequests = [];
  const plain = await listen(t, http.createServer((request, response) => {
    plainRequests.push(request.url);
    response.end("content");
  }));
  const secure = await listen(t, https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert) },
    (_request, response) => response.writeHead(302, { location: `http://127.0.0.1:${plain}/file` }).end()));
  const child = spawn(process.execPath, [path.join(packageCopy(directory), "scripts", "install.js")], {
    env: { ...process.env, NODE_EXTRA_CA_CERTS: cert, LABBY_RELEASE_BASE_URL: `https://localhost:${secure}` },
    stdio: ["ignore", "ignore", "pipe"],
  });
  const result = await finished(child);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /refusing a redirect from HTTPS/);
  assert.deepEqual(plainRequests, []);
});

test("an interrupted download fails the installation", async (t) => {
  const port = await listen(t, http.createServer((_request, response) => {
    response.writeHead(200, { "content-length": "1000" });
    response.write("x".repeat(100), () => response.destroy());
  }));
  const directory = temporaryDirectory(t);
  const child = spawn(process.execPath, [path.join(packageCopy(directory), "scripts", "install.js")], {
    env: { ...process.env, LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}` },
    stdio: ["ignore", "ignore", "pipe"],
  });
  const result = await finished(child);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /download interrupted/);
  assert.equal(fs.existsSync(path.join(directory, "package", "vendor")), false);
});

for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
  test(`installer removes its partial archive on ${signal}`, { timeout: 5000 }, async (t) => {
    const directory = temporaryDirectory(t);
    const scratch = path.join(directory, "scratch");
    fs.mkdirSync(scratch);
    const copy = packageCopy(directory);
    const target = targetFor();
    const vendor = path.join(copy, "vendor");
    fs.mkdirSync(vendor);
    fs.writeFileSync(path.join(vendor, target.binary), "previous binary");
    fs.writeFileSync(path.join(vendor, ".labby-release-version"), "v1.0.0\n");

    const port = await listen(t, http.createServer((_request, response) => {
      response.writeHead(200, { "content-length": "1000" });
      response.write("partial archive");
    }));
    const child = spawn(process.execPath, [path.join(copy, "scripts", "install.js")], {
      cwd: copy,
      env: {
        HOME: directory, LABBY_HOME: directory, TMPDIR: scratch, PATH: scratch,
        LABBY_VERSION: "v2.0.0", LABBY_RELEASE_BASE_URL: `http://127.0.0.1:${port}`,
      },
      stdio: ["ignore", "ignore", "pipe"],
    });
    const exited = finished(child);
    try {
      // Wait for bytes on disk so this exercises an interrupted archive write.
      while (true) {
        const [temp] = fs.readdirSync(scratch);
        const archive = temp && path.join(scratch, temp, target.asset);
        if (archive && fs.statSync(archive, { throwIfNoEntry: false })?.size > 0) break;
        assert.equal(child.exitCode, null, "installer exited before writing the archive");
        await delay(10, undefined, { signal: t.signal });
      }
      assert.equal(child.kill(signal), true);
      const result = await exited;
      assert.equal(result.signal, signal, result.stderr);
      assert.deepEqual(fs.readdirSync(scratch), [], "installer left a temporary download directory");
      assert.equal(fs.readFileSync(path.join(vendor, target.binary), "utf8"), "previous binary");
      assert.equal(fs.readFileSync(path.join(vendor, ".labby-release-version"), "utf8"), "v1.0.0\n");
    } finally {
      if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
      await exited;
    }
  });
}

test("a stalled download ends with a message", async (t) => {
  const port = await listen(t, http.createServer((request, response) => {
    if (request.url === "/silent") return;
    if (request.url === "/moved") return void response.writeHead(302, { location: "/silent" }).end();
    response.writeHead(200, { "content-length": "1000" });
    response.write("x".repeat(100));
  }));
  const file = path.join(temporaryDirectory(t), "file");
  const sockets = new Set();
  const mute = await listen(t, net.createServer((socket) => sockets.add(socket.on("error", () => {}))));
  t.after(() => sockets.forEach((socket) => socket.destroy()));
  // The last one connects, then never answers the TLS handshake.
  const addresses = ["silent", "partial", "moved"].map((route) => `http://127.0.0.1:${port}/${route}`);
  for (const address of [...addresses, `https://127.0.0.1:${mute}/`]) {
    await assert.rejects(download(address, file, { idleTimeoutMs: 200 }), /no data for 0.2 seconds/);
  }
});

test("answers without a file are errors", async (t) => {
  const port = await listen(t, http.createServer((request, response) => {
    if (request.url === "/missing") response.writeHead(404).end("no such release");
    else request.socket.end("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: other\r\n\r\n");
  }));
  const file = path.join(temporaryDirectory(t), "file");
  await assert.rejects(download(`http://127.0.0.1:${port}/missing`, file), /download failed \(404\) from http:\/\/127\.0\.0\.1:\d+\/missing$/);
  await assert.rejects(download(`http://127.0.0.1:${port}/switch`, file), /no usable response/);
  assert.equal(fs.existsSync(file), false);
});

test("the installer reports its result and keeps credentials out of its messages", async (t) => {
  const directory = temporaryDirectory(t);
  const asset = targetFor().asset;
  fs.writeFileSync(path.join(directory, "labby"), "program");
  assert.equal(spawnSync("tar", ["-czf", path.join(directory, asset), "-C", directory, "labby"]).status, 0);
  const archive = fs.readFileSync(path.join(directory, asset));
  let digest = crypto.createHash("sha256").update(archive).digest("hex");
  // Only the shared checksum list exists, so the installer has to fall back to it.
  const port = await listen(t, http.createServer((request, response) => {
    if (!request.url.startsWith("/moved/")) response.writeHead(302, { location: `/moved${request.url}` }).end();
    else if (request.url.endsWith(asset)) response.end(archive);
    else if (request.url.endsWith("/SHA256SUMS")) response.end(`${digest}  ${asset}\n`);
    else response.writeHead(404).end();
  }));
  const script = path.join(packageCopy(directory), "scripts", "install.js");
  const binary = path.join(directory, "package", "vendor", "labby");
  const install = (env) => finished(spawn(process.execPath, [script], {
    env: { ...process.env, LABBY_RELEASE_BASE_URL: `http://user:secret@127.0.0.1:${port}`, ...env },
    stdio: ["ignore", "ignore", "pipe"],
  }));

  const skipped = await install({ LABBY_SKIP_DOWNLOAD: "1" });
  assert.equal(skipped.status, 0, skipped.stderr);
  const misconfigured = await install({ LABBY_RELEASE_BASE_URL: "nowhere" });
  assert.equal(misconfigured.status, 1);
  assert.match(misconfigured.stderr, /check LABBY_RELEASE_BASE_URL/);

  const expected = digest;
  digest = "0".repeat(64);
  const mismatched = await install();
  assert.equal(mismatched.status, 1);
  assert.match(mismatched.stderr, /checksum mismatch/);
  assert.equal(fs.existsSync(binary), false);

  digest = expected;
  const installed = await install();
  assert.equal(installed.status, 0, installed.stderr);
  assert.match(installed.stderr, /downloading http:\/\/127\.0\.0\.1:/);
  assert.doesNotMatch(mismatched.stderr + installed.stderr, /secret/);
  assert.equal(fs.readFileSync(binary, "utf8"), "program");
});

test("a missing extraction program is named", (t) => {
  const directory = temporaryDirectory(t);
  const searchPath = process.env.PATH;
  process.env.PATH = directory;
  t.after(() => { process.env.PATH = searchPath; });
  assert.throws(() => extract(path.join(directory, "file.tar.gz"), path.join(directory, "out"), "tar.gz"), /tar ENOENT/);
});

test("an unwritable destination is an error", async (t) => {
  const port = await listen(t, http.createServer((_request, response) => response.end("content")));
  await assert.rejects(download(`http://127.0.0.1:${port}/file`, path.join(temporaryDirectory(t), "missing", "file")), /ENOENT/);
});
