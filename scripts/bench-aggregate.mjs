// Matrix outputs travel separately to stay below per-variable OS limits.
// Validate the serialized artifact too: this is exactly what the gate reads.
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { checkComparison, makeComparison, sets } from "./check-comparison.mjs";

const sha = process.env.GITHUB_SHA;
const raw = sets.map(name => {
  const value = process.env[`SET_${name.replaceAll("-", "_").toUpperCase()}`];
  if (!value) throw new Error(`No benchmark output for ${name}`);
  return JSON.parse(value);
});
const report = makeComparison(raw, sha);
writeFileSync("comparison.json", JSON.stringify(report, null, 2) + "\n");
const result = checkComparison(JSON.parse(readFileSync("comparison.json", "utf8")), sha);

function speed(op) {
  return `${op.speedup.toFixed(4)}× vs ${op.leader}; ${op.vsZip.toFixed(4)}× vs ZIP`;
}

const lines = [
  `## BoxIt ${report.version} — full comparison on \`${sha}\``,
  "",
  result.passed ? "All targets met." : "**Decision required:** performance or size target missed.",
  "",
  "Each set uses one host, two threads, warm cache, one warm-up and five verified round trips.",
  "Times include process startup, disk I/O and final placement. TAR and copy are I/O references only.",
  "",
  "| Set | Pack | Unpack | Size vs ZIP | Missed |",
  "|---|---|---|---:|---|",
];
for (const set of result.sets) {
  const missed = ["pack", "unpack", "size"].filter(key => !set[key].passed);
  const size = `${(set.size.vsZip * 100).toFixed(4)}%`;
  lines.push(`| ${set.name} | ${speed(set.pack)} | ${speed(set.unpack)} | ${size} | ${missed.join(", ") || "—"} |`);
}
lines.push("", "Raw timings, tree hashes, peak RSS, ranges, rates and no-pattern controls: `comparison.json`.", "");
const markdown = lines.join("\n");
console.log(markdown);
if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, markdown);
