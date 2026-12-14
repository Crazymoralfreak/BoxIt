import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { childEnv, commands, inspectTree } from "./bench-comparison.mjs";
import { checkComparison, conditions, makeComparison, order, version } from "./check-comparison.mjs";

const sha = "a".repeat(40);
const other = "b".repeat(40);
const shapes = [
  ["mixed", 240, 67_108_747],
  ["one-large", 1, 268_435_456],
  ["many-small", 20_000, 68_902_373],
  ["over-4gib", 1, 4_294_967_297],
  ["small-100k", 100_000, 344_972_843],
  ["repeating", 1, 134_217_728],
  ["incompressible", 1, 134_217_728],
  ["real-source", 37, 300_000],
];

// The warm-up is much faster, the final sample much slower. The fastest
// compressed competitors also have the largest archives.
function fixture() {
  return shapes.map(([name, files, bytes], index) => {
    const digest = String(index + 1).repeat(64);
    const rounds = [1, 101, 97, 100, 80, 3000].map((value, round) => order(round).map(id => {
      const fast = ["copy", "tar", "boxit-no-pattern"].includes(id);
      const measure = factor => ({ ns: factor * value * 10_000, peakKiB: 1000 + round });
      const packedBytes = { zip: 1_000_000, boxit: 1_100_000, copy: bytes }[id] ?? 9_000_000;
      return {
        id, digest, packedBytes,
        pack: measure(fast ? 1 : id === "boxit" ? 2 : id === "7zip-7z" ? 20 : 30),
        unpack: measure(fast ? 1 : id === "boxit" ? 3 : id === "tar.lz4" ? 30 : 60),
      };
    }));
    return {
      name, files, bytes, digest, rounds, sha, version,
      conditions: { ...conditions },
      source: `${sha}:src`,
      host: { machine: "runner", os: "linux", cpu: "x64", memoryBytes: 2 ** 32, sevenZip: "7-Zip" },
    };
  });
}

const check = raw => checkComparison(JSON.parse(JSON.stringify(makeComparison(raw, sha))), sha);

test("full profile: median, spread, peak memory, throughput and independent leaders at exact limits", () => {
  const result = check(fixture());
  assert.equal(result.passed, true);
  assert.equal(result.sets.length, 8);
  const { pack, unpack, size, rows } = result.sets[0];
  assert.equal(Object.keys(rows).length, 10);
  assert.equal(rows.boxit.pack.medianNs, 2_000_000);
  assert.equal(rows.boxit.pack.minNs, 1_600_000);
  assert.equal(rows.boxit.pack.maxNs, 60_000_000);
  assert.equal(rows.boxit.pack.peakKiB, 1005);
  assert.equal(rows.boxit.pack.mbPerSecond, 33_554.3735);
  assert.equal(rows.boxit.pack.filesPerSecond, 120_000);
  assert.equal(pack.leader, "7zip-7z");
  assert.equal(unpack.leader, "tar.lz4");
  assert.equal(pack.speedup, 10);
  assert.equal(unpack.speedup, 10);
  assert.equal(pack.vsZip, 15);
  assert.equal(unpack.vsZip, 20);
  assert.equal(pack.vsControl, 0.5);
  assert.equal(size.vsZip, 1.1);
});

for (const dimension of ["pack", "unpack", "size"]) {
  test(`a single ${dimension} miss before rounding on one set requires a decision`, () => {
    const raw = fixture();
    const sample = raw[7].rounds[3].find(row => row.id === "boxit");
    if (dimension === "size") sample.packedBytes += 1;
    else sample[dimension].ns += 1;
    const result = check(raw);
    assert.equal(result.passed, false);
    assert.deepEqual(result.sets.filter(set => !set.passed).map(set => set.name), ["real-source"]);
    assert.equal(result.sets[7][dimension].passed, false);
  });
}

for (const [label, change] of [
  ["missing set", report => report.sets.pop()],
  ["duplicate set", report => { report.sets[1] = report.sets[0]; }],
  ["small corpus", report => { report.sets[4].files = 1_000; }],
  ["truncated large file", report => { report.sets[3].bytes = 2 ** 32; }],
  ["wrong source checkout", report => { report.sets[7].source = `${other}:src`; }],
  ["duplicate content", report => { report.sets[7].digest = report.sets[0].digest; }],
  ["wrong profile", report => { report.profile = "historical"; }],
  ["different version", report => { report.version = "1.2.345"; }],
  ["different SHA", report => { report.sha = other; }],
  ["mixed commits", report => { report.sets[4].sha = other; }],
  ["missing host", (_, set) => { delete set.host; }],
  ["wrong threads", (_, set) => { set.conditions.threads = 1; }],
  ["missing round", (_, set) => set.rounds.pop()],
  ["missing warm-up", (_, set) => set.rounds.shift()],
  ["wrong order", (_, set) => set.rounds[2].reverse()],
  ["missing competitor", (_, set) => set.rounds[1].splice(1, 1)],
  ["missing control", (_, set) => set.rounds[0].splice(7, 1)],
  ["missing copy", (_, set) => set.rounds[0].pop()],
  ["zero time", (_, __, row) => { row.pack.ns = 0; }],
  ["fractional time", (_, __, row) => { row.pack.ns = 0.1; }],
  ["nonfinite time", (_, __, row) => { row.unpack.ns = Infinity; }],
  ["missing memory", (_, __, row) => { delete row.unpack.peakKiB; }],
  ["invalid size", (_, __, row) => { row.packedBytes = -1; }],
  ["missing unpack", (_, __, row) => { delete row.unpack; }],
  ["restoration mismatch", (_, __, row) => { row.digest = "f".repeat(64); }],
  ["missing summary", report => { delete report.summary; }],
  ["forged verdict", report => { report.summary.passed = false; }],
  ["forged median", report => { report.summary.sets[0].rows.boxit.pack.medianNs = 1; }],
]) {
  test(`invalid evidence throws: ${label}`, () => {
    const report = makeComparison(fixture(), sha);
    const set = report.sets.at(-1);
    change(report, set, set.rounds[0][0]);
    assert.throws(() => checkComparison(report, sha));
  });
}

test("a speed miss cannot mask failed restoration in a later set", () => {
  const raw = fixture();
  raw[0].rounds[3].find(row => row.id === "boxit").pack.ns++;
  const report = makeComparison(raw, sha);
  assert.equal(report.summary.passed, false);
  report.sets.at(-1).rounds[5][1].digest = "f".repeat(64);
  assert.throws(() => checkComparison(report, sha), /restored tree mismatch/);
});

test("missing report or expected commit is never a performance miss", () => {
  const report = makeComparison(fixture(), sha);
  assert.throws(() => checkComparison(null, sha));
  assert.throws(() => checkComparison(report, undefined));
  assert.throws(() => checkComparison(report, other));
  assert.throws(() => checkComparison({ ...report, sha: "a" }, "a"));
});

test("only the control child disables the codec; all tools extract their own output", () => {
  const original = process.env.BOXIT_BENCH_NO_PATTERN;
  for (const id of order(0)) {
    assert.equal(childEnv(id).BOXIT_BENCH_NO_PATTERN, id === "boxit-no-pattern" ? "1" : undefined);
    const [pack, unpack] = commands(id, "boxit-cli", "7zz", "src", "packed", "out");
    assert(pack.includes("packed"));
    if (id === "copy") {
      assert(unpack.includes(join("packed", "src")));
    } else {
      assert(unpack.includes("packed"));
      const external = id.startsWith("7zip-");
      for (const args of [pack, unpack]) {
        assert.equal(args[0], external ? "7zz" : "boxit-cli");
        if (external) assert(args.includes("-mmt=2"));
        else assert.equal(args[args.indexOf("--threads") + 1], "2");
      }
      if (external) assert(pack.includes(id === "7zip-7z" ? "-t7z" : "-tzip"));
    }
  }
  assert.equal(process.env.BOXIT_BENCH_NO_PATTERN, original);
});

function temp(t) {
  const dir = mkdtempSync(join(tmpdir(), "boxit-comparison-test-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test("verification detects changed bytes of the same length and extra empty directories", t => {
  const dir = temp(t);
  const file = join(dir, "piece");
  writeFileSync(file, "first");
  const original = inspectTree(dir);
  assert.equal(original.bytes, 5);
  assert.equal(original.files, 1);
  writeFileSync(file, "other");
  assert.notEqual(inspectTree(dir).digest, original.digest);
  writeFileSync(file, "first");
  assert.deepEqual(inspectTree(dir), original);
  mkdirSync(join(dir, "extra"));
  assert.notEqual(inspectTree(dir).digest, original.digest);
});

test("matrix aggregation emits a gate-readable artifact even on a performance miss", t => {
  const cwd = temp(t);
  const env = { ...process.env, GITHUB_SHA: sha, GITHUB_STEP_SUMMARY: join(cwd, "summary.md") };
  const raw = fixture();
  raw[2].rounds[3].find(row => row.id === "boxit").unpack.ns++;
  for (const set of raw) {
    env[`SET_${set.name.replaceAll("-", "_").toUpperCase()}`] = JSON.stringify(set);
  }
  const script = fileURLToPath(new URL("./bench-aggregate.mjs", import.meta.url));
  execFileSync(process.execPath, [script], { cwd, env });
  const report = JSON.parse(readFileSync(join(cwd, "comparison.json"), "utf8"));
  assert.equal(checkComparison(report, sha).passed, false);
  assert.match(readFileSync(env.GITHUB_STEP_SUMMARY, "utf8"), /Decision required/);
});
