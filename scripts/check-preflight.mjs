// Gate for the v* release tag. Invalid or incomplete evidence always throws.
// A complete report that misses 10× or 110% exits 2: stop for a human decision.
// --accept-decision records that choice and still requires every correctness gate.
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkComparison } from "./check-comparison.mjs";
import { checkCoverage } from "./check-coverage.mjs";

const { version } = JSON.parse(readFileSync(new URL("../package.json", import.meta.url)));

export const ciJobs = [
  "Interface",
  "Rust (Windows)",
  "Core (ubuntu-latest)",
  "Core (macos-latest)",
  "No network in the archive crates",
  "Dependencies (advisories)",
  "Dependencies (bans licenses sources)",
  "Security advisories (cargo audit)",
];

export const fuzzTargets = [
  "open", "zip", "sevenz", "tar", "streams", "ar", "cpio", "lha", "cab", "iso", "wim", "rar", "boxit",
];

export function defaultGh(args, options = {}) {
  return execFileSync("gh", args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    ...options,
  });
}

function parse(text, label) {
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new Error(`${label}: ${error.message}`);
  }
}

function requireRun(runs, workflow, sha) {
  const matches = runs.filter((run) => run.workflowName === workflow && run.headSha === sha);
  if (!matches.length) throw new Error(`Missing ${workflow} run for ${sha}`);
  const completed = matches.filter((run) => run.status === "completed");
  if (!completed.length) throw new Error(`${workflow} for ${sha} has not finished`);
  const success = completed.find((run) => run.conclusion === "success");
  if (!success) throw new Error(`${workflow} for ${sha} did not succeed`);
  return success;
}

function requireJobs(jobs, names, label) {
  const byName = new Map(jobs.map((job) => [job.name, job]));
  for (const name of names) {
    const job = byName.get(name);
    if (!job) throw new Error(`${label}: missing job ${name}`);
    if (job.status !== "completed" || job.conclusion !== "success") {
      throw new Error(`${label}: job ${name} is ${job.status}/${job.conclusion}`);
    }
  }
}

function loadArtifact(gh, runId, name, file) {
  const dir = mkdtempSync(join(tmpdir(), `boxit-${name}-`));
  try {
    gh(["run", "download", String(runId), "-n", name, "-D", dir]);
    return parse(readFileSync(join(dir, file), "utf8"), `${name}/${file}`);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function isReleaseBench(run) {
  return run.workflowName === "Benchmarks"
    && run.status === "completed"
    && run.conclusion === "success"
    && (run.event === "workflow_dispatch" || /release/i.test(run.displayTitle ?? ""));
}

export function checkPreflight(sha, tag, { gh = defaultGh, acceptDecision = false } = {}) {
  if (typeof sha !== "string" || !/^[0-9a-f]{40}$/.test(sha)) {
    throw new Error(`Invalid commit SHA: ${sha}`);
  }
  if (tag !== `v${version}`) {
    throw new Error(`Tag ${tag} does not match v${version}`);
  }

  const runs = parse(
    gh(["run", "list", "--commit", sha, "--limit", "100", "--json",
      "databaseId,workflowName,headSha,status,conclusion,event,displayTitle"]),
    "workflow runs",
  );
  const ci = requireRun(runs, "CI", sha);
  const coverage = requireRun(runs, "Coverage", sha);
  const fuzz = requireRun(runs, "Fuzzing", sha);
  const benches = runs.filter((run) => run.headSha === sha && isReleaseBench(run));

  requireJobs(parse(gh(["run", "view", String(ci.databaseId), "--json", "jobs"]), "CI jobs").jobs, ciJobs, "CI");
  requireJobs(
    parse(gh(["run", "view", String(fuzz.databaseId), "--json", "jobs"]), "Fuzzing jobs").jobs,
    fuzzTargets,
    "Fuzzing",
  );

  checkCoverage(loadArtifact(gh, coverage.databaseId, "core-coverage", "coverage.json"), sha);

  if (!benches.length) {
    throw new Error(`Missing successful release Benchmarks for ${sha}`);
  }
  let comparison;
  let lastError;
  for (const run of benches) {
    try {
      comparison = loadArtifact(gh, run.databaseId, "comparison", "comparison.json");
      break;
    } catch (error) {
      lastError = error;
    }
  }
  if (!comparison) {
    throw lastError ?? new Error(`Missing comparison artifact for ${sha}`);
  }

  const summary = checkComparison(comparison, sha);
  if (!summary.passed) {
    const misses = summary.sets.filter((set) => !set.passed).map((set) => {
      const parts = [];
      if (!set.pack.passed) parts.push(`pack ${set.pack.speedup.toFixed(3)}× vs ${set.pack.leader}`);
      if (!set.unpack.passed) parts.push(`unpack ${set.unpack.speedup.toFixed(3)}× vs ${set.unpack.leader}`);
      if (!set.size.passed) parts.push(`size ${set.size.vsZip.toFixed(3)}× ZIP`);
      return `${set.name}: ${parts.join(", ")}`;
    });
    if (!acceptDecision) {
      const error = new Error(`Release paused for a decision:\n${misses.join("\n")}`);
      error.code = "DECISION_REQUIRED";
      throw error;
    }
  }
  return { sha, tag, version, comparison: summary, decisionAccepted: !summary.passed };
}

if (import.meta.main) {
  try {
    const acceptDecision = process.argv.includes("--accept-decision");
    const [sha, tag] = process.argv.slice(2).filter((arg) => arg !== "--accept-decision");
    const result = checkPreflight(sha, tag, { acceptDecision });
    const note = result.decisionAccepted ? " after an explicit decision" : "";
    console.log(`Preflight passed for ${result.tag} at ${result.sha}${note}`);
  } catch (error) {
    console.error(error.message);
    process.exit(error.code === "DECISION_REQUIRED" ? 2 : 1);
  }
}
