"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const packageRoot = path.resolve(__dirname, "..");

function temporaryDirectory(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "labby-download-"));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  return directory;
}

async function listen(t, server) {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => {
    server.close();
    server.closeAllConnections?.();
  });
  return server.address().port;
}

// Run a script of an installed copy of the package, as npm lays it out.
function packageCopy(directory) {
  const copy = path.join(directory, "package");
  for (const entry of ["bin", "lib", "scripts", "package.json"]) {
    fs.cpSync(path.join(packageRoot, entry), path.join(copy, entry), { recursive: true });
  }
  return copy;
}

function finished(child) {
  let stderr = "";
  child.stderr.on("data", (chunk) => { stderr += chunk; });
  return new Promise((resolve) => child.on("close", (status, signal) => resolve({ status, signal, stderr })));
}

module.exports = { finished, listen, packageCopy, temporaryDirectory };
