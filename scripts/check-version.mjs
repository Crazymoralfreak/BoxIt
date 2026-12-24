// All BoxIt manifests and lockfiles must agree, including the workspace
// crates used by fuzz/. The private boxit-fuzz harness has its own version.
//
//   node scripts/check-version.mjs
//   node scripts/check-version.mjs v0.0.4    also check the release tag

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (...parts) => readFileSync(join(root, ...parts), "utf8");

const cargo = read("Cargo.toml");
const workspace = /^\[workspace\.package\][^[]*?^version\s*=\s*"([^"]+)"/m.exec(cargo);
const npmLock = JSON.parse(read("package-lock.json"));
const versions = {
  "package.json": JSON.parse(read("package.json")).version,
  "package-lock.json": npmLock.version,
  'package-lock.json packages[""]': npmLock.packages?.[""]?.version,
  "src-tauri/tauri.conf.json": JSON.parse(read("src-tauri", "tauri.conf.json")).version,
  "Cargo.toml": workspace?.[1],
};

function checkLock(file, required) {
  // Seed required crates so a missing package cannot silently pass.
  for (const name of required) versions[`${file} (${name})`] = undefined;
  for (const entry of read(file).split(/^\[\[package\]\]$/m)) {
    const name = /^name = "(boxit(?:-[^"]+)?)"$/m.exec(entry)?.[1];
    if (!name || name === "boxit-fuzz") continue;
    const key = `${file} (${name})`;
    if (versions[key] !== undefined) throw new Error(`Duplicate ${key}`);
    versions[key] = /^version = "([^"]+)"$/m.exec(entry)?.[1];
  }
}

const members = /^members\s*=\s*\[([^\]]+)\]/m.exec(cargo)?.[1];
if (!members) throw new Error("Missing Cargo.toml workspace members");
const names = Array.from(members.matchAll(/"([^"]+)"/g), ([, dir]) => {
  const name = /^\[package\][^[]*?^name\s*=\s*"([^"]+)"/m.exec(read(dir, "Cargo.toml"))?.[1];
  if (!name) throw new Error(`Missing package name in ${dir}/Cargo.toml`);
  return name;
});
checkLock("Cargo.lock", names);
checkLock("fuzz/Cargo.lock", ["boxit-codecs", "boxit-core"]);

const expected = versions["package.json"];
if (typeof expected !== "string" || !/^\d+\.\d+\.\d+$/.test(expected)) {
  throw new Error(`Invalid package.json version: ${expected}`);
}
const tag = process.argv[2];
if (tag !== undefined && tag !== `v${expected}`) {
  console.error(`Release tag ${tag} does not match v${expected}`);
  process.exit(1);
}
const wrong = Object.entries(versions).filter(([, version]) => version !== expected);
if (wrong.length > 0) {
  for (const [file, version] of wrong) {
    console.error(`${file}: version ${version ?? "is missing"}, expected ${expected}`);
  }
  process.exit(1);
}
console.log(`Version ${expected} matches all manifests and lockfiles${tag ? ` and ${tag}` : ""}.`);
