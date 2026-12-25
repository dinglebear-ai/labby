"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");
const { download } = require("../scripts/install");
const { finished, listen, packageCopy, temporaryDirectory } = require("./helpers");

test("follows relative redirects and stops after five", async (t) => {
  const requests = [];
  const port = await listen(t, http.createServer((request, response) => {
    requests.push(request.url);
    const hop = Number(/^\/hop\/(\d+)$/.exec(request.url)?.[1]);
    if (request.url === "/loop") response.writeHead(302, { location: "/loop" }).end();
    else if (request.url === "/nowhere") response.writeHead(302).end();
    else if (hop) response.writeHead(302, { location: `../hop/${hop - 1}` }).end();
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

test("a stalled download ends with a message", async (t) => {
  const port = await listen(t, http.createServer((request, response) => {
    if (request.url === "/silent") return;
    response.writeHead(200, { "content-length": "1000" });
    response.write("x".repeat(100));
  }));
  const file = path.join(temporaryDirectory(t), "file");
  for (const route of ["silent", "partial"]) {
    await assert.rejects(download(`http://127.0.0.1:${port}/${route}`, file, { idleTimeoutMs: 200 }), /no data for 0.2 seconds/);
  }
});

test("an unwritable destination is an error", async (t) => {
  const port = await listen(t, http.createServer((_request, response) => response.end("content")));
  await assert.rejects(download(`http://127.0.0.1:${port}/file`, path.join(temporaryDirectory(t), "missing", "file")), /ENOENT/);
});
