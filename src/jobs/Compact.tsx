import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useRef, useState } from "react";
import { api, toAppError } from "../api";
import { Dialog } from "../components/Dialog";
import CreateDialog from "../dialogs/CreateDialog";
import { useT } from "../i18n";
import type { AppError, CreateChoices, FormatInfo, JobInfo } from "../types";
import ProgressDialog from "./ProgressDialog";
import QuestionDialog from "./QuestionDialog";
import { isFinished, needsReview, withJob } from "./state";

const close = () => void getCurrentWindow().close();
const minimize = () => void getCurrentWindow().minimize();

/** A single Explorer invocation can extract several archives in queue order. */
export default function Compact({ label, formats, choices, cores }: {
  label: string;
  formats: FormatInfo[];
  choices: CreateChoices;
  cores: number;
}) {
  const { t, error } = useT();
  const [sources, setSources] = useState<string[]>([]);
  const [ids, setIds] = useState<number[]>([]);
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [failure, setFailure] = useState<AppError | null>(null);
  const [review, setReview] = useState(0);
  const presented = useRef(false);

  const present = () => {
    if (presented.current) return;
    presented.current = true;
    void api.windowShow();
  };

  useEffect(() => {
    let alive = true;
    let stop: (() => void) | undefined;
    // Subscribe before queueing: even a password prompt or an immediate
    // failure can arrive before the command returns its job numbers.
    void listen<JobInfo>("jobs:changed", ({ payload }) => {
      if (alive && payload.owner === label) setJobs((current) => withJob(current, payload));
    }).then(async (unlisten) => {
      if (!alive) {
        unlisten();
        return;
      }
      stop = unlisten;
      try {
        const started = await api.shellStart();
        if (!alive) return;
        setSources(started.sources);
        setIds(started.jobs);
        // Explorer must never stay invisible: show as soon as the request is taken.
        if (started.sources.length > 0 || started.jobs.length > 0) {
          present();
        }
      } catch (reason: unknown) {
        if (alive) {
          setFailure(toAppError(reason));
          present();
        }
      }
    }).catch((reason: unknown) => {
      if (alive) {
        setFailure(toAppError(reason));
        present();
      }
    });
    return () => {
      alive = false;
      stop?.();
    };
  }, [label]);

  const pending = jobs.find((job) => !isFinished(job.state));
  const complete = ids.length > 0 && !pending && jobs.length === ids.length;
  const leftovers = complete ? jobs.filter(needsReview) : [];
  const summary = leftovers[review];
  const question = pending?.question;
  const dialog = sources.length > 0;
  const waiting = ids.length > 0 && !complete;

  useEffect(() => {
    if (failure || dialog || question || summary || waiting) {
      present();
      return;
    }
    if (complete && review >= leftovers.length) {
      close();
    }
  }, [failure, dialog, question?.id, summary?.id, waiting, complete, review, leftovers.length]);

  return (
    <main className="compact">
      {failure ? (
        <Dialog title={t("jobs.title")} onClose={close}
          footer={<button type="button" onClick={close}>{t("common.close")}</button>}>
          <p className="notice error">{error(failure)}</p>
        </Dialog>
      ) : dialog ? (
        <CreateDialog
          formats={formats}
          choices={choices}
          cores={cores}
          sources={sources}
          onStarted={(_, id) => {
            setSources([]);
            setIds([id]);
            present();
          }}
          onClose={close}
        />
      ) : pending && question ? (
        <QuestionDialog key={question.id} question={question}
          onReply={(reply) => void api.jobAnswer(pending.id, question.id, reply)} />
      ) : pending ? (
        <ProgressDialog job={pending} onClose={minimize} />
      ) : summary ? (
        <ProgressDialog job={summary} onClose={() => setReview((index) => index + 1)} />
      ) : waiting ? (
        <Dialog title={t("jobs.title")} onClose={minimize}
          footer={<button type="button" onClick={minimize}>{t("jobs.background")}</button>}>
          <p className="dim">{t("jobs.preparing")}</p>
        </Dialog>
      ) : null}
    </main>
  );
}
