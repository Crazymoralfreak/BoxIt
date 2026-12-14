// collect runs on each builder. prepare and verify-draft both run on the
// publisher, with six separate artifact directories under staged/.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { copyFileSync, createReadStream, lstatSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const { version } = JSON.parse(readFileSync("package.json", "utf8"));
const tag = `v${version}`;
const output = "release-out";
const manifestPath = join(output, "latest.json");

// macOS produces BoxIt.app.tar.gz for both architectures. Rename the archive
// and its matching sidecar together before moving them off the builder.
function asset(folder, suffix, ...keys) {
  const name = `BoxIt_${version}_${suffix}`;
  const source = folder === "macos" ? "BoxIt.app.tar.gz" : name;
  const path = folder ? join("target", "release", "bundle", folder, source) : source;
  return { name, path, keys };
}

const packages = {
  "windows-x86_64": [
    asset("nsis", "x64-setup.exe", "windows-x86_64", "windows-x86_64-nsis"),
    asset(null, "x64-portable.zip"),
  ],
  "windows-aarch64": [
    asset("nsis", "arm64-setup.exe", "windows-aarch64", "windows-aarch64-nsis"),
  ],
  "darwin-aarch64": [
    asset("dmg", "aarch64.dmg"),
    asset("macos", "aarch64.app.tar.gz", "darwin-aarch64", "darwin-aarch64-app"),
  ],
  "darwin-x86_64": [
    asset("dmg", "x64.dmg"),
    asset("macos", "x64.app.tar.gz", "darwin-x86_64", "darwin-x86_64-app"),
  ],
  "linux-x86_64": [
    asset("deb", "amd64.deb", "linux-x86_64-deb"),
    asset("appimage", "amd64.AppImage", "linux-x86_64", "linux-x86_64-appimage"),
  ],
  "linux-aarch64": [
    asset("deb", "arm64.deb", "linux-aarch64-deb"),
    asset("appimage", "aarch64.AppImage", "linux-aarch64", "linux-aarch64-appimage"),
  ],
};

function checkFile(path) {
  const file = lstatSync(path);
  assert(file.isFile() && file.size > 0, `Expected a non-empty file: ${path}`);
  return file.size;
}

function collect(platform) {
  assert(Object.hasOwn(packages, platform), `Unknown platform: ${platform}`);
  mkdirSync(output);
  for (const { name, path, keys } of packages[platform]) {
    checkFile(path);
    copyFileSync(path, join(output, name));
    if (keys.length && process.env.GITHUB_EVENT_NAME !== "workflow_dispatch") {
      checkFile(`${path}.sig`);
      copyFileSync(`${path}.sig`, join(output, `${name}.sig`));
    }
  }
}

function checkNames(actual, expected, location) {
  assert.deepEqual([...actual].sort(), [...expected].sort(), `Unexpected file list in ${location}`);
}

function prepareOrVerify(prepare) {
  assert.equal(process.env.GITHUB_REF_NAME, tag, "Tag must match package.json");
  assert(process.env.GITHUB_REPOSITORY, "Missing GitHub repository");
  const base = `https://github.com/${process.env.GITHUB_REPOSITORY}/releases`;
  const platforms = {};
  const files = ["latest.json"];
  checkNames(readdirSync("staged"), Object.keys(packages).map((id) => `boxit-${id}`), "staged");
  if (prepare) mkdirSync(output);
  for (const [id, assets] of Object.entries(packages)) {
    const dir = join("staged", `boxit-${id}`);
    const expected = assets.flatMap(({ name, keys }) => keys.length ? [name, `${name}.sig`] : [name]);
    checkNames(readdirSync(dir), expected, dir);
    for (const { name, keys } of assets) {
      const path = join(dir, name);
      checkFile(path);
      if (prepare) copyFileSync(path, join(output, name));
      files.push(name);
      if (!keys.length) continue;
      checkFile(`${path}.sig`);
      const signature = readFileSync(`${path}.sig`, "utf8").trim();
      assert(signature, `Empty updater signature for ${name}`);
      for (const key of keys) {
        assert(!platforms[key], `Duplicate updater target: ${key}`);
        platforms[key] = { signature, url: `${base}/download/${tag}/${name}` };
      }
    }
  }

  const expected = { version, notes: `${base}/tag/${tag}`, platforms };
  if (prepare) {
    const manifest = { ...expected, pub_date: new Date().toISOString() };
    writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  }
  checkNames(readdirSync(output), files, output);
  for (const name of files) checkFile(join(output, name));
  const { pub_date, ...manifest } = JSON.parse(readFileSync(manifestPath, "utf8"));
  assert.equal(new Date(pub_date).toISOString(), pub_date, "Invalid publication date");
  assert.deepEqual(manifest, expected, "Incomplete or incorrect update manifest");
  return files;
}

async function verifyDraft(files) {
  const draft = JSON.parse(readFileSync(0, "utf8"));
  assert.equal(draft.draft, true, "Expected a draft");
  assert.equal(draft.tag_name, tag, "Unexpected release tag");
  checkNames(draft.assets.map((entry) => entry.name), files, "GitHub draft");
  // Verify the manifest bytes as well as every file its final URLs reference.
  for (const { name, state, size, digest } of draft.assets) {
    const path = join(output, name);
    assert.equal(state, "uploaded", `Incomplete upload: ${name}`);
    assert.equal(size, checkFile(path), `Size mismatch: ${name}`);
    const hash = createHash("sha256");
    for await (const chunk of createReadStream(path)) hash.update(chunk);
    assert.equal(digest, `sha256:${hash.digest("hex")}`, `Digest mismatch: ${name}`);
  }
}

const [command, platform] = process.argv.slice(2);
if (command === "collect") collect(platform);
else if (command === "prepare") prepareOrVerify(true);
else if (command === "verify-draft") await verifyDraft(prepareOrVerify(false));
else throw new Error("Expected collect <platform>, prepare or verify-draft");
