import assert from "node:assert/strict";
import test from "node:test";
import { checkCoverage, summarizeLcov } from "./check-coverage.mjs";

const sha = "a".repeat(40);
const report = { sha, covered: 99, total: 100 };

test("accepts exactly 99% and full coverage for the requested commit", () => {
  checkCoverage(report, sha);
  checkCoverage({ sha, covered: 1, total: 1 }, sha);
});

test("rejects ratios that round up to 99%, including near the safe integer limit", () => {
  for (const total of [100_000, 9_007_199_254_740_899]) {
    const covered = Number((99n * BigInt(total) - 1n) / 100n);
    assert.throws(() => checkCoverage({ sha, covered, total }, sha), /below 99%/);
    checkCoverage({ sha, covered: covered + 1, total }, sha);
  }
});

test("rejects absent, invalid and mismatched commit identities", () => {
  assert.throws(() => checkCoverage(null, sha), /SHA/);
  assert.throws(() => checkCoverage(report, "b".repeat(40)), /SHA/);
  assert.throws(() => checkCoverage({ ...report, sha: undefined }, sha), /SHA/);
  for (const invalid of [undefined, "", "abc", "z".repeat(40)]) {
    assert.throws(() => checkCoverage({ ...report, sha: invalid }, invalid), /SHA/);
  }
});

test("rejects empty, impossible, missing and non-integer counts", () => {
  for (const [covered, total] of [[0, 0], [-1, 1], [101, 100], [0, -1]]) {
    assert.throws(() => checkCoverage({ sha, covered, total }, sha), /counts/);
  }
  for (const value of [undefined, null, "100", 99.5, NaN, Infinity, 2 ** 53]) {
    assert.throws(() => checkCoverage({ ...report, covered: value }, sha), /counts/);
    assert.throws(() => checkCoverage({ ...report, total: value }, sha), /counts/);
  }
});

test("preserves exact counts and per-file missed ranges on a failing run", () => {
  const lcov = [
    "SF:one.rs", "DA:1,0", "DA:2,0", "DA:3,1", "DA:7,0", "LF:4", "LH:1", "end_of_record",
    "SF:two.rs", "DA:4,0", "DA:6,0", "LF:2", "LH:0", "end_of_record",
    "SF:three.rs", "DA:1,7", "LF:1", "LH:1", "end_of_record",
  ].join("\r\n");
  const { report, uncovered } = summarizeLcov(lcov, sha);
  assert.deepEqual(report, { sha, covered: 2, total: 7 });
  assert.deepEqual(uncovered, ["one.rs: 1-2, 7", "two.rs: 4, 6"]);
  assert.throws(() => checkCoverage(report, sha), /below 99%/);
});

test("does not silently drop files with missing counters", () => {
  assert.throws(() => summarizeLcov("SF:one.rs\nLF:1\nend_of_record", sha), /Invalid LCOV/);
});
