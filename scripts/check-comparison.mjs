// Shared by the benchmark producer and release gate. Never decide from a
// displayed ratio, a precomputed "passed" flag, or a subset of the runs.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

export const version = JSON.parse(readFileSync(new URL("../package.json", import.meta.url))).version;

// Full-scale counts and bytes from corpus.rs, not the smoke-test variants.
// The final tree is the tracked frontend source of the candidate commit.
const shapes = {
  mixed: [240, 67_108_747],
  "one-large": [1, 268_435_456],
  "many-small": [20_000, 68_902_373],
  "over-4gib": [1, 4_294_967_297],
  "small-100k": [100_000, 344_972_843],
  repeating: [1, 134_217_728],
  incompressible: [1, 134_217_728],
  "real-source": null,
};
export const sets = Object.keys(shapes);
const competitors = ["zip", "7z", "tar.zst", "tar.lz4", "7zip-zip", "7zip-7z"];
const participants = ["boxit", ...competitors, "boxit-no-pattern", "tar", "copy"];
export const conditions = {
  threads: 2,
  cache: "warm",
  level: "normal",
  externalLevel: 5,
  warmups: 1,
  runs: 5,
  timer: "wall-ns",
  memory: "peak-rss-kib",
};

// Round zero is a complete, verified warm-up; rotate the starting participant.
export function order(round) {
  return [...participants.slice(round), ...participants.slice(0, round)];
}

function positive(value, label) {
  assert(Number.isSafeInteger(value) && value > 0, `Invalid ${label}`);
}

function stats(samples, operation, { files, bytes }) {
  const times = samples.map(sample => sample[operation].ns).sort((a, b) => a - b);
  const medianNs = times[Math.floor(times.length / 2)];
  return {
    medianNs,
    minNs: times[0],
    maxNs: times.at(-1),
    peakKiB: Math.max(...samples.map(sample => sample[operation].peakKiB)),
    mbPerSecond: bytes * 1000 / medianNs,
    filesPerSecond: files * 1e9 / medianNs,
  };
}

function speed(rows, operation) {
  const time = id => rows[id][operation].medianNs;
  const leader = competitors.reduce((a, b) => time(a) <= time(b) ? a : b);
  return {
    leader,
    speedup: time(leader) / time("boxit"),
    vsZip: time("zip") / time("boxit"),
    vsControl: time("boxit-no-pattern") / time("boxit"),
    passed: BigInt(time(leader)) >= 10n * BigInt(time("boxit")),
  };
}

function summarizeSet(set, name, sha) {
  assert.equal(set.name, name, `Unexpected set at ${name}`);
  assert.equal(set.sha, sha, `${name}: wrong commit`);
  assert.equal(set.version, version, `${name}: wrong version`);
  assert.deepEqual(set.conditions, conditions, `${name}: wrong measurement conditions`);
  for (const field of ["machine", "os", "cpu", "sevenZip"]) {
    assert.equal(typeof set.host[field], "string", `${name}: missing ${field}`);
    assert(set.host[field].trim(), `${name}: empty ${field}`);
  }
  positive(set.host.memoryBytes, `${name} machine memory`);
  positive(set.files, `${name} files`);
  positive(set.bytes, `${name} bytes`);
  if (shapes[name]) {
    assert.deepEqual([set.files, set.bytes], shapes[name], `${name}: not the full corpus`);
  } else {
    assert.equal(set.source, `${sha}:src`, `${name}: wrong source tree`);
  }
  assert.match(set.digest, /^[0-9a-f]{64}$/, `${name}: invalid source digest`);
  assert(Array.isArray(set.rounds) && set.rounds.length === conditions.warmups + conditions.runs,
    `${name}: missing or extra round`);

  const samples = Object.fromEntries(participants.map(id => [id, []]));
  for (const [index, round] of set.rounds.entries()) {
    assert(Array.isArray(round), `${name}: invalid round ${index}`);
    assert.deepEqual(round.map(sample => sample.id), order(index), `${name}: participants in round ${index}`);
    for (const sample of round) {
      const label = `${name}/${sample.id} round ${index}`;
      assert.equal(sample.digest, set.digest, `${label}: restored tree mismatch`);
      positive(sample.packedBytes, `${label} size`);
      if (sample.id === "copy") assert.equal(sample.packedBytes, set.bytes, `${label}: incomplete copy`);
      for (const op of ["pack", "unpack"]) {
        positive(sample[op].ns, `${label} ${op} time`);
        positive(sample[op].peakKiB, `${label} ${op} peak memory`);
      }
      if (index >= conditions.warmups) samples[sample.id].push(sample);
    }
  }
  const rows = {};
  for (const [id, runs] of Object.entries(samples)) {
    const sizes = runs.map(run => run.packedBytes);
    rows[id] = {
      minBytes: Math.min(...sizes),
      maxBytes: Math.max(...sizes),
      pack: stats(runs, "pack", set),
      unpack: stats(runs, "unpack", set),
    };
  }
  // If the encoder is nondeterministic, the largest archive must still fit
  // against the smallest Normal ZIP. Never filter competitors by their size.
  const boxitBytes = rows.boxit.maxBytes;
  const zipBytes = rows.zip.minBytes;
  const size = {
    boxitBytes,
    zipBytes,
    vsZip: boxitBytes / zipBytes,
    passed: 10n * BigInt(boxitBytes) <= 11n * BigInt(zipBytes),
  };
  const pack = speed(rows, "pack");
  const unpack = speed(rows, "unpack");
  return { name, rows, pack, unpack, size, passed: pack.passed && unpack.passed && size.passed };
}

function summarize(report, sha) {
  assert.match(sha, /^[0-9a-f]{40}$/, "Expected a full commit SHA");
  assert.equal(report.sha, sha, "Wrong comparison commit");
  assert.equal(report.schema, 1);
  assert.equal(report.profile, "release");
  assert.match(version, /^\d+\.\d+\.\d+$/);
  assert.equal(report.version, version, "Wrong comparison version");
  assert(Array.isArray(report.sets) && report.sets.length === sets.length, "Incomplete corpus");
  const results = sets.map((name, index) => summarizeSet(report.sets[index], name, sha));
  assert.equal(new Set(report.sets.map(set => set.digest)).size, sets.length, "Duplicate corpus");
  return { passed: results.every(result => result.passed), sets: results };
}

export function makeComparison(rawSets, sha) {
  const report = { schema: 1, profile: "release", sha, version, sets: rawSets };
  return { ...report, summary: summarize(report, sha) };
}

// Invalid evidence always throws, even if another set already missed a target.
// Only a complete, correct report can be referred for a performance decision.
export function checkComparison(report, sha) {
  const summary = summarize(report, sha);
  assert.deepEqual(report.summary, summary, "Comparison summary differs from raw measurements");
  return summary;
}
