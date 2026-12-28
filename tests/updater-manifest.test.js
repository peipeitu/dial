const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const test = require("node:test");

const root = path.resolve(__dirname, "..");
const script = path.join(root, "scripts", "write-latest-json.js");

function artifactFixture(t) {
  const artifactsDir = fs.mkdtempSync(path.join(os.tmpdir(), "dial-updater-"));
  t.after(() => fs.rmSync(artifactsDir, { recursive: true, force: true }));

  const windowsInstaller = path.join(artifactsDir, "Dial_1.2.3_x64-setup.exe");
  const linuxAppImage = path.join(artifactsDir, "Dial_1.2.3_amd64.AppImage");

  fs.writeFileSync(windowsInstaller, "windows installer");
  fs.writeFileSync(`${windowsInstaller}.sig`, "windows signature");
  fs.writeFileSync(linuxAppImage, "linux appimage");
  fs.writeFileSync(`${linuxAppImage}.sig`, "linux signature");

  const deb = path.join(artifactsDir, "Dial_1.2.3_amd64.deb");
  fs.writeFileSync(deb, "linux deb");
  fs.writeFileSync(`${deb}.sig`, "deb signature");
  return { artifactsDir, linuxAppImage, windowsInstaller, deb };
}

function runManifest(artifactsDir, tag = "v1.2.3") {
  const outputPath = path.join(artifactsDir, "latest.json");
  const result = spawnSync(
    process.execPath,
    [
      script,
      "--artifacts",
      artifactsDir,
      "--output",
      outputPath,
      "--repo",
      "owner/repo",
      "--tag",
      tag,
    ],
    { encoding: "utf8" },
  );
  return { outputPath, result };
}

test("updater manifest uses GitHub's normalized release asset names", (t) => {
  const { artifactsDir } = artifactFixture(t);
  const { outputPath, result } = runManifest(artifactsDir);

  assert.equal(result.status, 0, result.stderr);
  const manifest = JSON.parse(fs.readFileSync(outputPath, "utf8"));

  assert.equal(
    manifest.platforms["windows-x86_64"].url,
    "https://github.com/owner/repo/releases/download/v1.2.3/Dial_1.2.3_x64-setup.exe",
  );
  assert.equal(
    manifest.platforms["linux-x86_64"].url,
    "https://github.com/owner/repo/releases/download/v1.2.3/Dial_1.2.3_amd64.AppImage",
  );
  assert.equal(manifest.platforms["windows-x86_64"].signature, "windows signature");
  assert.equal(manifest.platforms["linux-x86_64"].signature, "linux signature");
  assert.deepEqual(manifest.platforms["linux-x86_64-appimage"], manifest.platforms["linux-x86_64"]);
  assert.deepEqual(manifest.platforms["linux-x86_64-deb"], {
    url: "https://github.com/owner/repo/releases/download/v1.2.3/Dial_1.2.3_amd64.deb",
    signature: "deb signature",
  });
  assert.equal("pub_date" in manifest, false);
});

test("updater manifest rejects a missing signature", (t) => {
  const { artifactsDir, linuxAppImage } = artifactFixture(t);
  fs.rmSync(`${linuxAppImage}.sig`);

  const { result } = runManifest(artifactsDir);

  assert.equal(result.status, 1);
  assert.match(result.stderr, /Missing updater signature/);
});

test("updater manifest rejects duplicate platform installers", (t) => {
  const { artifactsDir } = artifactFixture(t);
  fs.writeFileSync(path.join(artifactsDir, "another-setup.exe"), "duplicate installer");

  const { result } = runManifest(artifactsDir);

  assert.equal(result.status, 1);
  assert.match(result.stderr, /Expected exactly one Windows NSIS installer, found 2/);
});

test("DEB requires a unique signed installer starting at v0.3.0", (t) => {
  const { artifactsDir, deb } = artifactFixture(t);
  fs.writeFileSync(`${deb}.sig`, " ");
  assert.match(runManifest(artifactsDir, "v0.3.0").result.stderr, /Missing updater signature/);
  fs.writeFileSync(path.join(artifactsDir, "extra.deb"), "duplicate");
  assert.match(runManifest(artifactsDir).result.stderr, /Linux DEB, found 2/);
  fs.rmSync(deb);
  fs.rmSync(path.join(artifactsDir, "extra.deb"));
  assert.match(runManifest(artifactsDir, "v0.3.0").result.stderr, /Linux DEB, found 0/);
  const { result, outputPath } = runManifest(artifactsDir, "v0.2.0");
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(Object.keys(JSON.parse(fs.readFileSync(outputPath)).platforms),
    ["windows-x86_64", "linux-x86_64"]);
});

test("v0.3.0 updater displays the upgrade warning without the full changelog", (t) => {
  const { artifactsDir } = artifactFixture(t);
  const { result, outputPath } = runManifest(artifactsDir, "v0.3.0");
  assert.equal(result.status, 0, result.stderr);
  const { notes } = JSON.parse(fs.readFileSync(outputPath));
  assert.match(notes, /back up.*ai-usage/);
  assert.match(notes, /Codex CLI/);
  assert.doesNotMatch(notes, /\n|##/);
});
