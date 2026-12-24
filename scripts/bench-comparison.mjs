// One release matrix job per set. Every round and every participant in a
// ratio runs on the SAME machine, with a fresh output and a warm input.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync, closeSync, mkdirSync, mkdtempSync, openSync, readdirSync,
  readFileSync, readSync, rmSync, statSync, writeFileSync,
} from "node:fs";
import { cpus, hostname, release, tmpdir, totalmem } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { conditions, order, sets, version } from "./check-comparison.mjs";

const buffer = Buffer.alloc(1024 * 1024);

// Read in bounded memory even for >4 GiB. A read without a hash warms the
// archive before extraction; neither warming nor verification is timed.
function read(path, hash) {
  const file = openSync(path, "r");
  let size = 0;
  try {
    for (;;) {
      const count = readSync(file, buffer, 0, buffer.length, null);
      if (!count) return size;
      hash?.update(buffer.subarray(0, count));
      size += count;
    }
  } finally {
    closeSync(file);
  }
}

// Include every path and type (including empty directories), not just a
// concatenation of file bytes or a digest of the expected files alone.
export function inspectTree(root) {
  const tree = createHash("sha256");
  let files = 0;
  let bytes = 0;
  function visit(dir) {
    const entries = readdirSync(join(root, dir), { withFileTypes: true });
    entries.sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
    for (const entry of entries) {
      const path = dir ? `${dir}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        tree.update(JSON.stringify(["dir", path]));
        visit(path);
      } else {
        assert(entry.isFile(), `Unexpected tree entry: ${path}`);
        const hash = createHash("sha256");
        const size = read(join(root, path), hash);
        tree.update(JSON.stringify(["file", path, size, hash.digest("hex")]));
        files++;
        bytes += size;
      }
    }
  }
  visit("");
  return { files, bytes, digest: tree.digest("hex") };
}

function text(program, args) {
  return execFileSync(program, args, { encoding: "utf8" }).trim();
}

function prepare(cli, name, input, sha) {
  mkdirSync(input);
  if (name === "real-source") {
    // Hold out the actual frontend, without generated, ignored or local files.
    const files = text("git", ["ls-tree", "-rz", "--name-only", sha, "--", "src"]);
    for (const path of files.split("\0").filter(Boolean)) {
      const dest = join(input, name, path);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, execFileSync("git", ["show", `${sha}:${path}`]));
    }
    return { ...inspectTree(input), source: `${sha}:src` };
  }
  const written = JSON.parse(text(cli, ["bench", "--set", name, "--corpus", input, "--full", "--json"]));
  const tree = inspectTree(input);
  assert.equal(written.length, 1);
  assert.equal(written[0].set, name);
  assert.equal(written[0].files, tree.files);
  assert.equal(written[0].bytes, tree.bytes);
  return tree;
}

export function commands(id, cli, sevenZip, source, archive, output) {
  const threads = String(conditions.threads);
  if (id === "copy") {
    const cp = ["cp", "-R", "--reflink=never", "--sparse=never"];
    return [[...cp, source, archive], [...cp, join(archive, source), output]];
  }
  if (id.startsWith("7zip-")) {
    const mt = `-mmt=${threads}`;
    return [
      [sevenZip, "a", `-t${id.slice(5)}`, `-mx=${conditions.externalLevel}`, mt, archive, source],
      [sevenZip, "x", mt, archive, `-o${output}`, "-y"],
    ];
  }
  const level = id.startsWith("boxit") ? [] : ["--level", conditions.level];
  return [
    [cli, "create", archive, source, ...level, "--threads", threads, "--quiet"],
    [cli, "extract", archive, "-o", output, "--threads", threads, "--quiet", "--no-limits"],
  ];
}

export function childEnv(id) {
  const env = { ...process.env };
  delete env.BOXIT_BENCH_NO_PATTERN;
  if (id === "boxit-no-pattern") env.BOXIT_BENCH_NO_PATTERN = "1";
  return env;
}

function sample(id, { cli, sevenZip, input, work, name, digest, bytes }) {
  const extension = id === "boxit-no-pattern" ? "boxit" : id.replace(/^7zip-/, "");
  const archive = join(work, `archive.${extension}`);
  const output = join(work, "unpacked");
  const memory = join(work, "rss");
  const [create, extract] = commands(id, cli, sevenZip, name, archive, output);
  const options = { cwd: input, env: childEnv(id), stdio: ["ignore", "ignore", "inherit"] };
  function measure(command) {
    const args = ["-f", "%M", "-o", memory, "--", ...command];
    const start = process.hrtime.bigint();
    execFileSync("/usr/bin/time", args, options);
    const ns = Number(process.hrtime.bigint() - start);
    const peakKiB = Number(readFileSync(memory, "utf8"));
    assert(Number.isSafeInteger(peakKiB) && peakKiB > 0, `Missing peak RSS: ${id}`);
    return { ns, peakKiB };
  }

  assert.equal(inspectTree(input).digest, digest, "Input corpus changed");
  mkdirSync(output);
  if (id === "copy") mkdirSync(archive);
  const pack = measure(create);
  let packedBytes;
  if (id === "copy") {
    const copy = inspectTree(archive);
    assert.equal(copy.digest, digest);
    packedBytes = copy.bytes;
  } else {
    packedBytes = statSync(archive).size;
    assert.equal(read(archive), packedBytes);
  }
  const unpack = measure(extract);
  const restored = inspectTree(output);
  assert.equal(restored.bytes, bytes);
  assert.equal(restored.digest, digest, `${name}/${id}: extracted tree differs`);
  rmSync(output, { recursive: true });
  rmSync(archive, { recursive: true });
  return { id, pack, unpack, packedBytes, digest: restored.digest };
}

function run(name, cli, sevenZip, report) {
  assert.equal(process.platform, "linux", "Release measurements use GNU time and GNU cp");
  assert(sets.includes(name), `Unknown comparison set: ${name}`);
  const sha = text("git", ["rev-parse", "HEAD"]);
  if (process.env.GITHUB_SHA) assert.equal(sha, process.env.GITHUB_SHA);
  assert.equal(text(cli, ["--version"]).split(/\s+/).at(-1), version);
  const host = {
    machine: hostname(), os: `linux ${release()}`, cpu: cpus()[0].model,
    memoryBytes: totalmem(), sevenZip: text(sevenZip, ["i"]).split("\n")[0],
  };
  const work = mkdtempSync(join(tmpdir(), "boxit-comparison-"));
  try {
    const input = join(work, "input");
    const source = prepare(cli, name, input, sha);
    const rounds = [];
    for (let round = 0; round < conditions.warmups + conditions.runs; round++) {
      rounds.push(order(round).map(id => {
        console.log(`${name} ${round === 0 ? "warm-up" : `round ${round}`} ${id}`);
        return sample(id, { cli, sevenZip, input, work, name, ...source });
      }));
    }
    const json = JSON.stringify({ name, sha, version, host, conditions, ...source, rounds });
    writeFileSync(report, json);
    if (process.env.GITHUB_OUTPUT) {
      // A unique, compact output per matrix key. Only the final, validated
      // aggregate is uploaded as an artifact.
      appendFileSync(process.env.GITHUB_OUTPUT, `${name.replaceAll("-", "_")}=${json}\n`);
    }
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [, , name, cli, sevenZip, report] = process.argv;
  run(name, resolve(cli), sevenZip, report);
}
