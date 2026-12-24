import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { makeComparison, conditions, order, version } from "./check-comparison.mjs";
import { checkPreflight, ciJobs, fuzzTargets } from "./check-preflight.mjs";

const sha = "a".repeat(40);
const tag = `v${version}`;

function shapes() {
  return [
    ["mixed", 240, 67_108_747],
    ["one-large", 1, 268_435_456],
    ["many-small", 20_000, 68_902_373],
    ["over-4gib", 1, 4_294_967_297],
    ["small-100k", 100_000, 344_972_843],
    ["repeating", 1, 134_217_728],
    ["incompressible", 1, 134_217_728],
    ["real-source", 37, 300_000],
  ].map(([name, files, bytes], index) => {
    const digest = String(index + 1).repeat(64);
    const rounds = [1, 101, 97, 100, 80, 3000].map((value, round) => order(round).map((id) => {
      const fast = ["copy", "tar", "boxit-no-pattern"].includes(id);
      const measure = (factor) => ({ ns: factor * value * 10_000, peakKiB: 1000 + round });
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

function jobs(names) {
  return names.map((name) => ({ name, status: "completed", conclusion: "success" }));
}

function harness({
  comparison = makeComparison(shapes(), sha),
  coverage = { sha, covered: 99, total: 100 },
  missing = new Set(),
  jobFailures = {},
} = {}) {
  const dir = mkdtempSync(join(tmpdir(), "boxit-preflight-"));
  const coverageDir = join(dir, "core-coverage");
  const comparisonDir = join(dir, "comparison");
  mkdirSync(coverageDir);
  mkdirSync(comparisonDir);
  writeFileSync(join(coverageDir, "coverage.json"), `${JSON.stringify(coverage)}\n`);
  writeFileSync(join(comparisonDir, "comparison.json"), `${JSON.stringify(comparison)}\n`);

  const runs = [
    { databaseId: 1, workflowName: "CI", headSha: sha, status: "completed", conclusion: "success", event: "push" },
    { databaseId: 2, workflowName: "Coverage", headSha: sha, status: "completed", conclusion: "success", event: "workflow_dispatch" },
    { databaseId: 3, workflowName: "Fuzzing", headSha: sha, status: "completed", conclusion: "success", event: "workflow_dispatch" },
    { databaseId: 4, workflowName: "Benchmarks", headSha: sha, status: "completed", conclusion: "success", event: "workflow_dispatch", displayTitle: "release" },
  ].filter((run) => !missing.has(run.workflowName));

  function gh(args) {
    if (args[0] === "run" && args[1] === "list") return JSON.stringify(runs);
    if (args[0] === "run" && args[1] === "view" && args[2] === "1") {
      const list = jobs(ciJobs).map((job) => jobFailures.CI?.[job.name]
        ? { ...job, conclusion: jobFailures.CI[job.name] }
        : job);
      return JSON.stringify({ jobs: list });
    }
    if (args[0] === "run" && args[1] === "view" && args[2] === "3") {
      const list = jobs(fuzzTargets).map((job) => jobFailures.Fuzzing?.[job.name]
        ? { ...job, conclusion: jobFailures.Fuzzing[job.name] }
        : job);
      return JSON.stringify({ jobs: list });
    }
    if (args[0] === "run" && args[1] === "download") {
      const name = args[args.indexOf("-n") + 1];
      const dest = args[args.indexOf("-D") + 1];
      if (name === "core-coverage") {
        writeFileSync(join(dest, "coverage.json"), readFileSync(join(coverageDir, "coverage.json")));
        return "";
      }
      if (name === "comparison") {
        writeFileSync(join(dest, "comparison.json"), readFileSync(join(comparisonDir, "comparison.json")));
        return "";
      }
      throw new Error(`unknown artifact ${name}`);
    }
    throw new Error(`unexpected gh ${args.join(" ")}`);
  }

  return {
    gh,
    cleanup: () => rmSync(dir, { recursive: true, force: true }),
  };
}

test("accepts a complete green candidate", () => {
  const { gh, cleanup } = harness();
  try {
    const result = checkPreflight(sha, tag, { gh });
    assert.equal(result.sha, sha);
    assert.equal(result.comparison.passed, true);
  } finally {
    cleanup();
  }
});

test("wrong tag or SHA is never a performance miss", () => {
  const { gh, cleanup } = harness();
  try {
    assert.throws(() => checkPreflight(sha, "v0.0.3", { gh }), /does not match/);
    assert.throws(() => checkPreflight("abc", tag, { gh }), /Invalid commit SHA/);
  } finally {
    cleanup();
  }
});

test("a missing CI job blocks the release", () => {
  const { gh, cleanup } = harness({
    jobFailures: { CI: { "Security advisories (cargo audit)": "failure" } },
  });
  try {
    assert.throws(() => checkPreflight(sha, tag, { gh }), /cargo audit/);
  } finally {
    cleanup();
  }
});

test("a missing fuzz target blocks the release", () => {
  const { gh, cleanup } = harness();
  const original = gh;
  function limited(args) {
    if (args[0] === "run" && args[1] === "view" && args[2] === "3") {
      return JSON.stringify({ jobs: jobs(fuzzTargets.slice(0, -1)) });
    }
    return original(args);
  }
  try {
    assert.throws(() => checkPreflight(sha, tag, { gh: limited }), /missing job boxit/);
  } finally {
    cleanup();
  }
});

test("coverage below 99% blocks the release", () => {
  const { gh, cleanup } = harness({ coverage: { sha, covered: 98, total: 100 } });
  try {
    assert.throws(() => checkPreflight(sha, tag, { gh }), /below 99%/);
  } finally {
    cleanup();
  }
});

test("a performance miss pauses for a decision without calling it invalid evidence", () => {
  const raw = shapes();
  for (const round of raw[0].rounds.slice(1)) {
    round.find((sample) => sample.id === "boxit").pack.ns *= 100;
  }
  const { gh, cleanup } = harness({ comparison: makeComparison(raw, sha) });
  try {
    try {
      checkPreflight(sha, tag, { gh });
      assert.fail("expected decision pause");
    } catch (error) {
      assert.equal(error.code, "DECISION_REQUIRED");
      assert.match(error.message, /paused for a decision/);
      assert.match(error.message, /mixed:/);
    }
  } finally {
    cleanup();
  }
});

test("an explicit decision publishes a complete miss without skipping correctness", () => {
  const raw = shapes();
  for (const round of raw[0].rounds.slice(1)) {
    round.find((sample) => sample.id === "boxit").pack.ns *= 100;
  }
  const accepted = harness({ comparison: makeComparison(raw, sha) });
  try {
    const result = checkPreflight(sha, tag, { gh: accepted.gh, acceptDecision: true });
    assert.equal(result.comparison.passed, false);
    assert.equal(result.decisionAccepted, true);
  } finally {
    accepted.cleanup();
  }

  const blocked = harness({
    comparison: makeComparison(raw, sha),
    coverage: { sha, covered: 98, total: 100 },
  });
  try {
    assert.throws(
      () => checkPreflight(sha, tag, { gh: blocked.gh, acceptDecision: true }),
      /below 99%/,
    );
  } finally {
    blocked.cleanup();
  }
});

test("incomplete workflows block the release", () => {
  for (const name of ["CI", "Coverage", "Fuzzing", "Benchmarks"]) {
    const { gh, cleanup } = harness({ missing: new Set([name]) });
    try {
      assert.throws(() => checkPreflight(sha, tag, { gh }), new RegExp(name));
    } finally {
      cleanup();
    }
  }
});
