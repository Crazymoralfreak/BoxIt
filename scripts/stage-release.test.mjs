import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./stage-release.mjs", import.meta.url));
const prefix = "BoxIt_0.0.4_";
const targets = {
  "windows-x86_64": ["nsis/x64-setup.exe", "x64-portable.zip"],
  "windows-aarch64": ["nsis/arm64-setup.exe"],
  "darwin-x86_64": ["dmg/x64.dmg", "macos/x64.app.tar.gz"],
  "darwin-aarch64": ["dmg/aarch64.dmg", "macos/aarch64.app.tar.gz"],
  "linux-x86_64": ["deb/amd64.deb", "appimage/amd64.AppImage"],
  "linux-aarch64": ["deb/arm64.deb", "appimage/aarch64.AppImage"],
};

function fixture(t) {
  const cwd = mkdtempSync(join(tmpdir(), "boxit-release-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  writeFileSync(join(cwd, "package.json"), JSON.stringify({ version: "0.0.4" }));
  const env = { GITHUB_REF_NAME: "v0.0.4", GITHUB_REPOSITORY: "example/BoxIt", GITHUB_EVENT_NAME: "push" };
  function run(args, draft) {
    execFileSync(process.execPath, [script, ...args], {
      cwd, env, input: JSON.stringify(draft), stdio: "pipe",
    });
  }
  const output = join(cwd, "release-out");
  const staged = join(cwd, "staged");
  mkdirSync(staged);
  function collect(id) {
    for (const relative of targets[id]) {
      const [folder, suffix] = relative.split("/");
      const name = folder === "macos" ? "BoxIt.app.tar.gz" : prefix + suffix;
      const path = suffix ? join(cwd, "target/release/bundle", folder, name) : join(cwd, prefix + folder);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, relative);
      if (suffix && folder !== "dmg") writeFileSync(`${path}.sig`, `${id}:${suffix}\n`);
    }
    run(["collect", id]);
    renameSync(output, join(staged, `boxit-${id}`));
  }
  return { env, output, staged, run, collect };
}

test("manual desktop builds keep only installable packages and updater archives", (t) => {
  const { env, staged, collect } = fixture(t);
  env.GITHUB_EVENT_NAME = "workflow_dispatch";
  collect("darwin-aarch64");
  assert.deepEqual(readdirSync(join(staged, "boxit-darwin-aarch64")).sort(), [
    `${prefix}aarch64.app.tar.gz`, `${prefix}aarch64.dmg`,
  ]);
});

test("publishing requires all six builds, both Mac updates and exact uploaded bytes", (t) => {
  const { env, output, staged, run, collect } = fixture(t);
  for (const id of Object.keys(targets)) collect(id);
  env.GITHUB_REF_NAME = "v0.0.3";
  assert.throws(() => run(["prepare"]), /Tag must match/);
  env.GITHUB_REF_NAME = "v0.0.4";
  run(["prepare"]);
  const assets = readdirSync(output).map((name) => {
    const data = readFileSync(join(output, name));
    const digest = `sha256:${createHash("sha256").update(data).digest("hex")}`;
    return { name, digest, size: data.length, state: "uploaded" };
  });
  assert.equal(assets.length, 12);
  assert(!assets.some(({ name }) => name.endsWith(".sig")));
  const draft = { draft: true, tag_name: "v0.0.4", assets };
  const verify = () => run(["verify-draft"], draft);
  verify();
  const path = join(output, "latest.json");
  const manifest = JSON.parse(readFileSync(path, "utf8"));
  const { platforms } = manifest;
  assert.equal(Object.keys(platforms).length, 14);
  for (const [id, bundles] of Object.entries(targets)) {
    for (const bundle of bundles) {
      const [folder, suffix] = bundle.split("/");
      if (!suffix || folder === "dmg") continue;
      const key = `${id}-${folder === "macos" ? "app" : folder}`;
      assert.equal(platforms[key].url, `https://github.com/example/BoxIt/releases/download/v0.0.4/${prefix}${suffix}`);
      assert.equal(platforms[key].signature, `${id}:${suffix}`);
      if (folder !== "deb") assert.deepEqual(platforms[id], platforms[key]);
    }
  }
  draft.draft = false;
  assert.throws(verify, /Expected a draft/);
  draft.draft = true;
  const removed = assets.pop();
  assert.throws(verify, /Unexpected file list/);
  assets.push({ ...removed, digest: "sha256:wrong" });
  assert.throws(verify, /Digest mismatch/);
  assets[assets.length - 1] = removed;
  platforms["darwin-aarch64"].url = platforms["darwin-x86_64"].url;
  writeFileSync(path, JSON.stringify(manifest));
  assert.throws(verify, /incorrect update manifest/);
  const archive = join(staged, "boxit-darwin-x86_64", `${prefix}x64.app.tar.gz`);
  writeFileSync(`${archive}.sig`, "  ");
  assert.throws(verify, /Empty updater signature/);
  rmSync(archive);
  assert.throws(verify, /Unexpected file list/);
  rmSync(join(staged, "boxit-linux-aarch64"), { recursive: true });
  assert.throws(verify, /Unexpected file list in staged/);
});
