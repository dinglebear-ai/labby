"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const {
  powershellExpandArchiveCommand,
  powershellLiteral,
} = require("../scripts/install");

test("quotes PowerShell literals for archive extraction", () => {
  assert.equal(powershellLiteral("C:\\Temp\\labby's.zip"), "'C:\\Temp\\labby''s.zip'");
});

test("builds Windows zip extraction command without PowerShell args", () => {
  const command = powershellExpandArchiveCommand(
    "C:\\Temp\\labby's.zip",
    "C:\\Users\\Docker\\vendor",
  );

  assert.match(command, /^Expand-Archive -LiteralPath /);
  assert.match(command, /'C:\\Temp\\labby''s.zip'/);
  assert.match(command, /'C:\\Users\\Docker\\vendor'/);
  assert.doesNotMatch(command, /\$args/);
});


test("npm installation replaces an unmarked or older binary and keeps the prior one on failure", async () => {
  const fs = require("node:fs"), os = require("node:os"), path = require("node:path");
  const { spawnSync } = require("node:child_process");
  const { installArchive, installationValid, recoverInstallation } = require("../scripts/install");
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "labby-install-"));
  const target = { binary: "labby", asset: "lab-aarch64-apple-darwin.tar.gz", archiveType: "tar.gz" };
  try {
    const stage = path.join(tmp, "release"), destination = path.join(tmp, "vendor");
    fs.mkdirSync(stage);
    fs.writeFileSync(path.join(stage, "labby"), "new binary");
    const archive = path.join(tmp, "release.tar.gz");
    assert.equal(spawnSync("tar", ["-czf", archive, "-C", stage, "labby"]).status, 0);
    fs.mkdirSync(destination);
    fs.writeFileSync(path.join(destination, "labby"), "interrupted binary");
    assert.equal(installationValid(destination, target, "v2.5.1"), false);
    await installArchive(archive, destination, target, "v2.5.1");
    assert.equal(installationValid(destination, target, "v2.5.1"), true);
    assert.equal(installationValid(destination, target, "v2.5.2"), false);
    assert.equal(fs.readFileSync(path.join(destination, "labby"), "utf8"), "new binary");
    assert.equal(fs.readFileSync(path.join(destination, ".labby-update-channel"), "utf8"), "stable\n");
    fs.renameSync(destination, destination + ".previous");
    recoverInstallation(destination);
    assert.equal(installationValid(destination, target, "v2.5.1"), true);
    const empty = path.join(tmp, "empty.tar.gz");
    fs.writeFileSync(path.join(stage, "README"), "no binary");
    assert.equal(spawnSync("tar", ["-czf", empty, "-C", stage, "README"]).status, 0);
    await assert.rejects(installArchive(empty, destination, target, "v2.5.2-dev.1"), /ENOENT/);
    assert.equal(installationValid(destination, target, "v2.5.1"), true);
    await installArchive(archive, destination, target, "v2.5.2-dev.10");
    assert.equal(fs.readFileSync(path.join(destination, ".labby-update-channel"), "utf8"), "dev\n");
  } finally { fs.rmSync(tmp, { recursive: true, force: true }); }
});
