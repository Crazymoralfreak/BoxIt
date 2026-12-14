import { readFileSync, writeFileSync } from "node:fs";
import { relative } from "node:path";

// Used both when producing the artifact and when checking it for a release.
export function checkCoverage(report, sha) {
  if (typeof sha !== "string" || !/^[0-9a-f]{40}$/.test(sha) || report?.sha !== sha) {
    throw new Error(`Invalid coverage SHA: got ${report?.sha}, expected ${sha}`);
  }
  const { covered, total } = report;
  if (!Number.isSafeInteger(covered) || !Number.isSafeInteger(total) ||
      total <= 0 || covered < 0 || covered > total) {
    throw new Error(`Invalid coverage counts: ${covered}/${total}`);
  }
  // A rounded display of 99.00% must not qualify a commit for release.
  if (100n * BigInt(covered) < 99n * BigInt(total)) {
    throw new Error(`Core coverage below 99%: ${covered}/${total} lines covered`);
  }
}

function ranges(lines) {
  const result = [];
  for (let i = 0; i < lines.length; i++) {
    const start = lines[i];
    while (lines[i + 1] === lines[i] + 1) i++;
    result.push(start === lines[i] ? start : `${start}-${lines[i]}`);
  }
  return result.join(", ");
}

export function summarizeLcov(lcov, sha) {
  const report = { sha, covered: 0, total: 0 };
  const uncovered = [];
  for (const record of lcov.split(/^end_of_record$/m)) {
    if (!record.trim()) continue;
    const file = /^SF:(.+)$/m.exec(record)?.[1];
    // Use LLVM's lines found/hit counters, not its rounded percentages.
    const total = Number(/^LF:(\d+)$/m.exec(record)?.[1]);
    const covered = Number(/^LH:(\d+)$/m.exec(record)?.[1]);
    if (!file || !Number.isSafeInteger(total) || !Number.isSafeInteger(covered) || covered > total) {
      throw new Error(`Invalid LCOV record for ${file ?? "unknown file"}`);
    }
    report.total += total;
    report.covered += covered;
    const missed = Array.from(record.matchAll(/^DA:(\d+),0(?:,|$)/gm), (match) => Number(match[1]));
    if (missed.length) uncovered.push(`${relative(process.cwd(), file)}: ${ranges(missed)}`);
  }
  return { report, uncovered };
}

if (import.meta.main) {
  const { GITHUB_SHA } = process.env;
  const { report, uncovered } = summarizeLcov(readFileSync(process.argv[2], "utf8"), GITHUB_SHA);
  const details = uncovered.join("\n") || "No uncovered lines.";
  writeFileSync("coverage.json", `${JSON.stringify(report)}\n`);
  writeFileSync("uncovered.txt", `${details}\n`);
  console.log(`Core coverage: ${report.covered}/${report.total} lines covered`);
  console.log(details);
  checkCoverage(report, GITHUB_SHA);
}
