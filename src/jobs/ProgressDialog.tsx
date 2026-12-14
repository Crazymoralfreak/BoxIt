import { api } from "../api";
import { Dialog } from "../components/Dialog";
import { baseName, useFormat } from "../format";
import { useT } from "../i18n";
import type { ExtractResult, JobInfo } from "../types";
import { isFinished, progressOf } from "./state";

function clock(seconds: number | null) {
  if (seconds === null) return "—";
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map((n) => String(n).padStart(2, "0"))
    .join(":");
}

function Meter({ label, fraction, caption }: { label: string; fraction: number | null; caption: string }) {
  const percent = fraction === null ? undefined : Math.floor(100 * Math.min(1, fraction));
  return (
    <div className="operation-meter">
      <div className="operation-line">
        <span className="label" title={caption}>{caption}</span>
        <strong>{percent === undefined ? "—" : `${percent}%`}</strong>
      </div>
      <div
        className={fraction === null ? "bar unknown" : "bar"}
        role="progressbar"
        aria-label={label}
        aria-valuenow={percent}
        aria-valuemin={0}
        aria-valuemax={100}
      >
        <span style={{ transform: `scaleX(${Math.min(1, fraction ?? 0)})` }} />
      </div>
    </div>
  );
}

export default function ProgressDialog({ job, onClose }: { job: JobInfo; onClose: () => void }) {
  const { t, td, error } = useT();
  const format = useFormat();
  const finished = isFinished(job.state);
  const paused = job.state === "paused";
  const total = progressOf(job);
  const current = job.activeFiles > 0 && job.fileBytesTotal ? job.fileBytesDone / job.fileBytesTotal : null;
  const skipped = job.state === "done" && job.kind === "extract" ? (job.result as ExtractResult) : null;
  const status = job.state !== "running" ? td(`jobs.state.${job.state}`)
    : job.finalizing ? t("jobs.finalizing")
    : !job.activeFiles && !job.entriesDone && !job.bytesDone ? t("jobs.preparing") : td("jobs.state.running");
  const volume = job.bytesTotal === null ? format.size(job.bytesDone)
    : t("jobs.progress", { done: format.size(job.bytesDone), total: format.size(job.bytesTotal) });

  return (
    <Dialog
      title={td(`jobs.kind.${job.kind}`)}
      onClose={onClose}
      footer={finished ? (
        <button type="button" className="primary" onClick={onClose}>{t("common.close")}</button>
      ) : (
        <>
          <button type="button" onClick={onClose} data-autofocus>{t("jobs.background")}</button>
          <span className="spacer" />
          <button type="button" disabled={job.state === "queued" || (job.finalizing && !paused)}
            onClick={() => void api.jobPause(job.id, !paused)}>
            {paused ? t("jobs.resume") : t("jobs.pause")}
          </button>
          <button type="button" disabled={job.finalizing && !paused} onClick={() => void api.jobCancel(job.id)}>
            {t("jobs.cancel")}
          </button>
        </>
      )}
    >
      <section className={paused ? "operation paused" : "operation"}>
        <div className="operation-line">
          <strong className="label" title={job.archive}>{baseName(job.archive)}</strong>
          <span className="dim">{status}</span>
        </div>
        {job.error && <p className="notice error" role="alert">{error(job.error)}</p>}
        {skipped && skipped.skippedTotal > 0 && (
          <details className="job-skipped" open>
            <summary>{t("jobs.skipped", { count: format.count(skipped.skippedTotal) })}</summary>
            <ul>{skipped.skipped.map((item, i) => (
              <li key={i}><span className="label" title={item.path}>{item.path}</span><span>{error(item.reason)}</span></li>
            ))}</ul>
          </details>
        )}
        {!finished && (
          <>
            <div>
              <div className="operation-line dim">
                <span>{t("jobs.currentFile")}</span>
                {job.activeFiles > 1 && <span>{t("jobs.moreActive", { count: job.activeFiles - 1 })}</span>}
              </div>
              <Meter label={t("jobs.currentFile")} caption={job.activeFiles ? job.current : "—"} fraction={current} />
            </div>
            <dl className="operation-stats">
              <dt>{t("jobs.elapsed")}</dt><dd>{clock(job.elapsedSeconds)}</dd>
              <dt>{t("jobs.remaining")}</dt><dd>{clock(job.finalizing ? null : job.etaSeconds)}</dd>
              <dt>{t("jobs.rate")}</dt>
              <dd>{job.speed === null || job.finalizing ? "—" : t("jobs.speed", { speed: format.size(job.speed) })}</dd>
            </dl>
            <Meter label={t("jobs.processed")} caption={`${t("jobs.processed")} · ${volume}`} fraction={total} />
          </>
        )}
      </section>
    </Dialog>
  );
}
