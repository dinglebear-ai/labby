#!/usr/bin/env node
"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const { pipeline } = require("node:stream");
const { spawnSync } = require("node:child_process");
const {
  binaryPath,
  downloadUrl,
  installRoot,
  releaseVersion,
  targetFor,
} = require("../lib/platform");

function log(message) {
  process.stderr.write(`labby: ${message}\n`);
}

const REDIRECT_STATUSES = [301, 302, 303, 307, 308];
const MAX_REDIRECTS = 5;
// Covers name lookup, connection, response headers, and gaps between data.
const IDLE_TIMEOUT_MS = 30_000;

// Leave out credentials and signed query strings.
function shown(url) {
  return `${url.protocol}//${url.host}${url.pathname}`;
}

function parseUrl(address, base, problem) {
  try {
    return new URL(address, base);
  } catch {
    throw new Error(problem);
  }
}

function download(url, destination, { idleTimeoutMs = IDLE_TIMEOUT_MS, redirects = 0 } = {}) {
  return new Promise((resolve, reject) => {
    const target = new URL(url);
    if (!["https:", "http:"].includes(target.protocol)) {
      throw new Error(`unsupported download address ${shown(target)}`);
    }
    const client = target.protocol === "http:" ? http : https;
    let answered = false;
    const request = client.get(target, { timeout: idleTimeoutMs }, (response) => {
      answered = true;
      if (REDIRECT_STATUSES.includes(response.statusCode)) {
        request.destroy();
        try {
          const next = redirectTarget(target, response.headers.location, redirects);
          download(next, destination, { idleTimeoutMs, redirects: redirects + 1 }).then(resolve, reject);
        } catch (error) {
          reject(error);
        }
        return;
      }

      if (response.statusCode !== 200) {
        request.destroy();
        reject(new Error(`download failed (${response.statusCode}) from ${shown(target)}`));
        return;
      }

      pipeline(response, fs.createWriteStream(destination, { mode: 0o600 }), (error) => {
        if (error) reject(new Error(`download interrupted from ${shown(target)}: ${error.message}`));
        else resolve();
      });
    });

    request.on("timeout", () => {
      request.destroy(new Error(`no data for ${idleTimeoutMs / 1000} seconds`));
    });
    // After the response started, the pipeline reports the failure instead.
    request.on("error", (error) => reject(new Error(`download failed from ${shown(target)}: ${error.message}`)));
    // Node drops an unrequested protocol switch without a response or an error.
    request.on("close", () => {
      if (!answered) reject(new Error(`download failed from ${shown(target)}: no usable response`));
    });
  });
}

function redirectTarget(current, location, redirects) {
  if (redirects >= MAX_REDIRECTS) throw new Error(`too many redirects, last from ${shown(current)}`);
  if (!location) throw new Error(`redirect without a location from ${shown(current)}`);
  const next = parseUrl(location, current, `redirect to an invalid address from ${shown(current)}`);
  if (current.protocol === "https:" && next.protocol !== "https:") {
    throw new Error(`refusing a redirect from HTTPS to ${shown(next)}`);
  }
  return next;
}

function sha256(file) {
  const hash = crypto.createHash("sha256");
  hash.update(fs.readFileSync(file));
  return hash.digest("hex");
}

function checksumFromText(text, asset) {
  const lines = text.trim().split(/\r?\n/).filter(Boolean);
  for (const line of lines) {
    const parts = line.trim().split(/\s+/);
    const hash = parts[0] && parts[0].toLowerCase();
    const name = parts.slice(1).join(" ").replace(/^\*/, "");
    if (/^[a-f0-9]{64}$/.test(hash) && (!asset || !name || path.basename(name) === asset)) {
      return hash;
    }
  }
  throw new Error("checksum file does not contain a SHA-256 entry for " + asset);
}

async function verifyChecksum(url, archive) {
  const asset = path.basename(archive);
  const sidecarFile = archive + ".sha256";
  let expected;

  try {
    await download(url + ".sha256", sidecarFile);
    expected = checksumFromText(fs.readFileSync(sidecarFile, "utf8"), asset);
  } catch (sidecarError) {
    const manifestUrl = url.replace(/\/[^/]+$/, "/SHA256SUMS");
    const manifestFile = archive + ".SHA256SUMS";
    await download(manifestUrl, manifestFile);
    expected = checksumFromText(fs.readFileSync(manifestFile, "utf8"), asset);
  }

  const actual = sha256(archive);
  if (actual !== expected) {
    throw new Error("checksum mismatch for " + asset + ": expected " + expected + ", got " + actual);
  }

  log("verified checksum for " + asset);
}

function run(command, args, failureMessage) {
  const result = spawnSync(command, args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });

  if (result.status !== 0) {
    throw new Error((result.stderr || result.stdout || result.error?.message || failureMessage).trim());
  }
}

function extractTarGz(archive, destination) {
  run("tar", ["-xzf", archive, "-C", destination], "tar extraction failed");
}

function powershellLiteral(value) {
  return `'${String(value).replaceAll("'", "''")}'`;
}

function powershellExpandArchiveCommand(archive, destination) {
  return `Expand-Archive -LiteralPath ${powershellLiteral(archive)} -DestinationPath ${powershellLiteral(destination)} -Force`;
}

function extractZip(archive, destination) {
  if (process.platform === "win32") {
    run(
      "powershell.exe",
      [
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        powershellExpandArchiveCommand(archive, destination),
      ],
      "zip extraction failed",
    );
    return;
  }

  run("unzip", ["-q", archive, "-d", destination], "zip extraction failed");
}

function extract(archive, destination, archiveType) {
  fs.rmSync(destination, { recursive: true, force: true });
  fs.mkdirSync(destination, { recursive: true });

  if (archiveType === "tar.gz") {
    extractTarGz(archive, destination);
    return;
  }

  if (archiveType === "zip") {
    extractZip(archive, destination);
    return;
  }

  throw new Error(`unsupported archive type: ${archiveType}`);
}

async function main() {
  if (process.env.LABBY_SKIP_DOWNLOAD === "1") {
    log("skipping binary download because LABBY_SKIP_DOWNLOAD=1");
    return;
  }

  const target = targetFor();
  const destination = binaryPath();
  const version = releaseVersion();

  recoverInstallation(installRoot());
  if (installationValid(installRoot(), target, version)) {
    log(`${path.basename(destination)} already installed for ${version}`);
    return;
  }

  for (const signal of SIGNALS) process.on(signal, interrupt);
  let tempDir;
  try {
    tempDir = makeTemporary(path.join(os.tmpdir(), "labby-mcp-install-"));
    const archive = path.join(tempDir, target.asset);
    const url = downloadUrl(target);
    log(`downloading ${shown(parseUrl(url, undefined, "invalid download address, check LABBY_RELEASE_BASE_URL"))}`);
    await download(url, archive);
    await verifyChecksum(url, archive);
    await installArchive(archive, installRoot(), target, version);
    log(`installed ${destination}`);
  } finally {
    if (tempDir) removeTemporary(tempDir);
    await receiveSignals();
    stopListening();
  }
}

// The launcher passes these on to the installer.
const SIGNALS = ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"];
// What an interrupted installation must not leave behind.
const temporary = new Set();

function makeTemporary(prefix) {
  const directory = fs.mkdtempSync(prefix);
  temporary.add(directory);
  return directory;
}

function removeTemporary(directory) {
  fs.rmSync(directory, { recursive: true, force: true });
  temporary.delete(directory);
}

function stopListening() {
  for (const signal of SIGNALS) process.removeListener(signal, interrupt);
}

// Clean up, then end by the same signal. The listeners stay until the end,
// because Ctrl-C arrives twice: from the terminal and from the launcher.
function interrupt(signal) {
  try {
    for (const directory of temporary) removeTemporary(directory);
  } finally {
    stopListening();
    process.kill(process.pid, signal);
  }
}

// Node holds a signal back while synchronous work runs, extraction included,
// and drops it if the listener is gone by then. The second turn of the event
// loop is the first one sure to have looked for signals.
async function receiveSignals() {
  for (let turn = 0; turn < 2; turn += 1) await new Promise((resolve) => setImmediate(resolve));
}

const RELEASE_MARKER = ".labby-release-version";

function requireReleaseBinary(root, target) {
  if (!fs.lstatSync(path.join(root, target.binary)).isFile()) throw new Error("release binary is not regular");
}

/** True only for a published directory whose marker names this exact release. */
function installationValid(root, target, version) {
  try {
    requireReleaseBinary(root, target);
    return fs.readFileSync(path.join(root, RELEASE_MARKER), "utf8") === `${version}\n`;
  } catch { return false; }
}

function recoverInstallation(root) {
  const backup = root + ".previous";
  if (!fs.existsSync(root) && fs.existsSync(backup)) fs.renameSync(backup, root);
}

async function installArchive(archive, root, target, version) {
  fs.mkdirSync(path.dirname(root), { recursive: true });
  const stage = makeTemporary(path.join(path.dirname(root), ".labby-install-"));
  const backup = root + ".previous";
  try {
    extract(archive, stage, target.archiveType);
    // Last chance to stop before the existing installation is replaced.
    await receiveSignals();
    requireReleaseBinary(stage, target);
    fs.chmodSync(path.join(stage, target.binary), 0o755);
    // Publish the selected channel with the verified binary directory, so a
    // failed activation restores both through the existing directory backup.
    const channel = /-dev\.[1-9][0-9]*$/.test(version) ? "dev" : "stable";
    fs.writeFileSync(path.join(stage, ".labby-update-channel"), `${channel}\n`, { mode: 0o600 });
    fs.writeFileSync(path.join(stage, RELEASE_MARKER), `${version}\n`, { mode: 0o600 });
    // Preserve the prior complete directory until the new one has been published.
    if (fs.existsSync(backup)) fs.rmSync(backup, { recursive: true, force: true });
    if (fs.existsSync(root)) fs.renameSync(root, backup);
    try { fs.renameSync(stage, root); }
    catch (error) { recoverInstallation(root); throw error; }
    fs.rmSync(backup, { recursive: true, force: true });
  } finally { removeTemporary(stage); }
}

if (require.main === module) {
  // Success is reported, never assumed: Node exits 0 if a promise never settles.
  process.exitCode = 1;
  main().then(
    () => { process.exitCode = 0; },
    (error) => log(error.message),
  );
}

module.exports = {
  download,
  extract,
  installArchive,
  installationValid,
  recoverInstallation,
  redirectTarget,
  powershellExpandArchiveCommand,
  powershellLiteral,
};
