const fs = require("fs");
const path = require("path");

const { requiredArtifacts } = require("./verify-updater-signatures.js");

const root = path.resolve(__dirname, "..");
const packageJson = require(path.join(root, "package.json"));

function argValue(name, fallback = "") {
  const prefix = `${name}=`;
  const inline = process.argv.find((arg) => arg.startsWith(prefix));
  if (inline) return inline.slice(prefix.length);
  const index = process.argv.indexOf(name);
  return index >= 0 ? process.argv[index + 1] || fallback : fallback;
}

function walkFiles(dir) {
  if (!fs.existsSync(dir)) return [];
  const entries = fs.readdirSync(dir, { withFileTypes: true });
  return entries.flatMap((entry) => {
    const fullPath = path.join(dir, entry.name);
    return entry.isDirectory() ? walkFiles(fullPath) : [fullPath];
  });
}

function findOne(files, predicate, label) {
  const matches = files.filter(predicate);
  if (matches.length !== 1) {
    throw new Error(`Expected exactly one ${label}, found ${matches.length}.`);
  }
  return matches[0];
}

function signatureFor(file) {
  const signaturePath = `${file}.sig`;
  const signature = fs.existsSync(signaturePath) ? fs.readFileSync(signaturePath, "utf8").trim() : "";
  if (!signature) {
    throw new Error(`Missing updater signature for ${file}.`);
  }
  return signature;
}

function releaseAssetName(file) {
  // GitHub replaces whitespace with periods when it stores release asset names.
  return path.basename(file).replace(/\s+/g, ".");
}

function assetUrl(repo, tag, file) {
  return `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(releaseAssetName(file))}`;
}

const artifactsDir = path.resolve(argValue("--artifacts", path.join(root, "release-artifacts")));
const outputPath = path.resolve(argValue("--output", path.join(artifactsDir, "latest.json")));
const repo = argValue("--repo", process.env.GITHUB_REPOSITORY || "peipeitu/dial");
const tag = argValue("--tag", process.env.GITHUB_REF_NAME || `v${packageJson.version}`);
const version = tag.replace(/^v/, "") || packageJson.version;
const files = walkFiles(artifactsDir);

const platforms = {};
for (const [platform, { suffix, label }] of Object.entries(requiredArtifacts(tag))) {
  const file = findOne(files, (candidate) => candidate.endsWith(suffix), label);
  platforms[platform] = { signature: signatureFor(file), url: assetUrl(repo, tag, file) };
}
if (platforms["linux-x86_64-deb"]) {
  platforms["linux-x86_64-appimage"] = platforms["linux-x86_64"];
}

const section = fs.readFileSync(path.join(root, "CHANGELOG.md"), "utf8")
  .split(/^## /m)
  .find((heading) => heading.startsWith(`${version} - `));
const body = section?.replace(/^[^\n]*\n/, "").trim();
const releaseNotes = argValue("--release-notes");
if (releaseNotes) {
  if (!body) throw new Error(`Missing release notes for ${version}.`);
  fs.writeFileSync(releaseNotes, `${body}\n`);
}

// The update dialog shows the short upgrade notice. Keep legacy bullet lists on GitHub.
const notice = body?.split(/\r?\n\r?\n/)[0];
// Older WebView2 clients cannot parse a re-stringified pub_date.
const latest = {
  version,
  notes: notice && !notice.startsWith("- ") ? notice : `Dial ${version}`,
  platforms,
};

fs.mkdirSync(path.dirname(outputPath), { recursive: true });
fs.writeFileSync(outputPath, `${JSON.stringify(latest, null, 2)}\n`);
console.log(`Wrote updater manifest to ${outputPath}`);
