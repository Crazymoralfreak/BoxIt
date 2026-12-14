// What the shell and the queue both ask of a job.

import type { ExtractResult, JobInfo, JobState } from "../types";

export function needsReview(job: JobInfo): boolean {
  return job.state === "failed" ||
    (job.state === "done" && job.kind === "extract" && (job.result as ExtractResult).skippedTotal > 0);
}

/** An event can arrive before the response to the command that queued the job. */
export function withJob(jobs: JobInfo[], job: JobInfo): JobInfo[] {
  const place = jobs.findIndex((known) => known.id === job.id);
  if (place < 0) {
    return [...jobs, job].sort((one, other) => one.id - other.id);
  }
  if (isFinished(jobs[place].state)) {
    return jobs;
  }
  const next = [...jobs];
  next[place] = job;
  return next;
}

/** A job that has nothing more to do. */
export function isFinished(state: JobState): boolean {
  switch (state) {
    case "done":
    case "failed":
    case "cancelled":
      return true;
    case "queued":
    case "running":
    case "paused":
      return false;
    default: {
      const unknown: never = state;
      throw new Error(`unknown job state: ${String(unknown)}`);
    }
  }
}

/** The part of the work done, from 0 to 1; `null` when the amount of work is not known. */
export function progressOf(job: JobInfo): number | null {
  if (job.bytesTotal === null) return null;
  if (job.bytesTotal > 0) {
    return Math.min(1, job.bytesDone / job.bytesTotal);
  }
  if (job.entriesTotal !== null && job.entriesTotal > 0) {
    return Math.min(1, job.entriesDone / job.entriesTotal);
  }
  return null;
}
