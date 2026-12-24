//! One queue for the long operations on archives: extraction, creation,
//! test.
//!
//! An operation already takes every processor, so the jobs run one at a
//! time, in the order they were added. A job reports its progress, can be
//! paused, resumed and cancelled, may stop to ask its user a question, and
//! announces every change through the listener: that is what the window
//! draws its list of operations and the progress on the taskbar from.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use boxit_core::{
    Budget, Conflict, ConflictAnswer, Control, EntryMeta, Error, Interaction, OpContext, Password,
    PasswordRequest, Progress, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Finished jobs kept in the list.
const FINISHED_KEPT: usize = 50;

/// How often a running job announces its progress.
const TICK: Duration = Duration::from_millis(100);

/// How often a waiting job looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(200);

/// The time left is not told before a job has worked this long: the first
/// moments of an operation say little about the rest of it.
const ETA_AFTER: Duration = Duration::from_secs(2);

/// How much the speed of the last tick weighs in the speed that is shown.
const SPEED_WEIGHT: f64 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobKind {
    Extract,
    Create,
    Test,
    Repair,
    Update,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// What a job stopped to ask. The number tells the answer which question
/// it is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Question {
    Password {
        id: u64,
        archive: String,
        /// The entry that needs the password, when it is one entry.
        entry: Option<String>,
        /// The password given before was wrong.
        retry: bool,
    },
    Conflict {
        id: u64,
        /// The file that is in the way.
        path: String,
        existing_size: u64,
        /// Seconds since 1970.
        existing_modified: Option<i64>,
        size: Option<u64>,
        modified: Option<i64>,
    },
    Symlink {
        id: u64,
        name: String,
        target: String,
    },
}

impl Question {
    fn id(&self) -> u64 {
        match self {
            Self::Password { id, .. } | Self::Conflict { id, .. } | Self::Symlink { id, .. } => *id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictChoice {
    Skip,
    Overwrite,
    Rename,
    /// Stop the whole operation.
    Cancel,
}

/// The answer to a [`Question`].
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Reply {
    /// `None` gives up on what needed the password.
    Password {
        password: Option<String>,
    },
    Conflict {
        choice: ConflictChoice,
        /// The same for every later conflict of the operation.
        #[serde(default)]
        all: bool,
    },
    Symlink {
        create: bool,
    },
}

impl Reply {
    /// Whether this is an answer to a question of that kind.
    fn fits(&self, question: &Question) -> bool {
        matches!(
            (self, question),
            (Self::Password { .. }, Question::Password { .. })
                | (Self::Conflict { .. }, Question::Conflict { .. })
                | (Self::Symlink { .. }, Question::Symlink { .. })
        )
    }
}

/// The public picture of a job.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub id: u64,
    /// The window that requested this operation, when there is one.
    pub owner: Option<String>,
    pub kind: JobKind,
    /// The archive the job reads or writes.
    pub archive: String,
    /// The folder an extraction goes to.
    pub target: Option<String>,
    pub state: JobState,
    /// Bytes of content processed so far.
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    pub entries_done: u64,
    pub entries_total: Option<u64>,
    /// The oldest active file, or the path reported by a legacy operation.
    pub current: String,
    pub file_bytes_done: u64,
    pub file_bytes_total: Option<u64>,
    pub active_files: u64,
    /// Time spent working, excluding pauses and questions.
    pub elapsed_seconds: u64,
    /// Closing the archive or placing the staged content.
    pub finalizing: bool,
    /// Bytes of content a second, lately.
    pub speed: Option<u64>,
    /// Seconds left, once enough work is done to tell.
    pub eta_seconds: Option<u64>,
    /// The job waits for an answer to this.
    pub question: Option<Question>,
    pub error: Option<Error>,
    /// What the job did, once it is done.
    pub result: Option<Value>,
}

/// Called on every change of a job.
pub type Listener = Arc<dyn Fn(&JobInfo) + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Entry {
    info: JobInfo,
    control: Control,
    /// Where the answer to the question of the job goes.
    answer: Option<Sender<Reply>>,
}

#[derive(Default)]
struct State {
    jobs: HashMap<u64, Entry>,
    /// Every job in the order it was added.
    order: Vec<u64>,
    running: Option<u64>,
    waiting: VecDeque<u64>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    listener: Mutex<Option<Listener>>,
    next_job: AtomicU64,
    next_question: AtomicU64,
}

impl Shared {
    fn announce(&self, info: &JobInfo) {
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener {
            listener(info);
        }
    }

    /// Changes the picture of a job and announces it.
    fn update(&self, id: u64, change: impl FnOnce(&mut Entry)) {
        let info = {
            let mut state = lock(&self.state);
            let Some(entry) = state.jobs.get_mut(&id) else {
                return;
            };
            change(entry);
            entry.info.clone()
        };
        self.announce(&info);
    }
}

struct ActiveFile {
    path: String,
    size: Option<u64>,
    bytes: Arc<AtomicU64>,
}

/// Locked at entry boundaries and on a tick, never for a block of data.
#[derive(Default)]
struct Counters {
    bytes_total: Option<u64>,
    entries_total: Option<u64>,
    entries_done: u64,
    next_file: u64,
    active: BTreeMap<u64, ActiveFile>,
    // Older callers report starts only. They are not completions until
    // the operation succeeds.
    legacy_path: String,
    legacy_started: u64,
    finalizing: bool,
}

/// What a running job reports its progress through and asks its questions
/// with: the progress and the interaction of its operation.
pub struct Ticket {
    id: u64,
    shared: Arc<Shared>,
    control: Control,
    bytes: AtomicU64,
    counters: Mutex<Counters>,
    /// One question at a time, however many threads have one.
    asking: Mutex<()>,
}

impl Ticket {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn control(&self) -> &Control {
        &self.control
    }

    /// The context of the operation of this job.
    pub fn context(self: &Arc<Self>, budget: Budget) -> OpContext {
        OpContext {
            control: self.control.clone(),
            progress: Arc::clone(self) as Arc<dyn Progress>,
            interaction: Arc::clone(self) as Arc<dyn Interaction>,
            budget,
        }
    }

    fn snapshot(&self, info: &mut JobInfo) {
        let counters = lock(&self.counters);
        info.entries_done = counters.entries_done;
        info.bytes_total = counters.bytes_total;
        info.entries_total = counters.entries_total;
        info.finalizing = counters.finalizing;
        info.active_files = counters.active.len() as u64;
        if let Some((_, file)) = counters.active.first_key_value() {
            info.current.clone_from(&file.path);
            info.file_bytes_done = file.bytes.load(Ordering::Acquire);
            info.file_bytes_total = file.size;
        } else {
            info.current.clone_from(&counters.legacy_path);
            info.file_bytes_done = 0;
            info.file_bytes_total = None;
        }
        info.bytes_done = self.bytes.load(Ordering::Relaxed);
    }

    /// Shows a question and waits for its answer. `None` when the job is
    /// cancelled before anyone answers.
    fn ask(&self, question: impl FnOnce(u64) -> Question) -> Option<Reply> {
        let _turn = lock(&self.asking);
        if self.control.is_cancelled() {
            return None;
        }
        let question = question(self.shared.next_question.fetch_add(1, Ordering::Relaxed));
        let (sender, receiver) = mpsc::channel();
        self.shared.update(self.id, |entry| {
            entry.info.question = Some(question);
            entry.info.speed = None;
            entry.info.eta_seconds = None;
            entry.answer = Some(sender);
        });
        let reply = loop {
            match receiver.recv_timeout(POLL) {
                Ok(reply) => break Some(reply),
                Err(RecvTimeoutError::Timeout) if self.control.is_cancelled() => break None,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };
        self.shared.update(self.id, |entry| {
            entry.info.question = None;
            entry.answer = None;
        });
        reply
    }
}

impl Progress for Ticket {
    fn total(&self, bytes: Option<u64>, entries: Option<u64>) {
        let mut counters = lock(&self.counters);
        // A repack extracts and then creates using the same ticket.
        if counters.finalizing {
            counters.finalizing = false;
            counters.entries_done = 0;
            self.bytes.store(0, Ordering::Relaxed);
        }
        counters.bytes_total = bytes;
        counters.entries_total = entries;
    }

    fn entry(&self, path: &str) {
        let mut counters = lock(&self.counters);
        counters.legacy_started += 1;
        path.clone_into(&mut counters.legacy_path);
    }

    fn advance(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn start_file(&self, path: &str, size: Option<u64>) -> Option<(u64, Arc<AtomicU64>)> {
        let bytes = Arc::new(AtomicU64::new(0));
        let file = ActiveFile {
            path: path.to_owned(),
            size,
            bytes: Arc::clone(&bytes),
        };
        let mut counters = lock(&self.counters);
        let id = counters.next_file;
        counters.next_file += 1;
        counters.active.insert(id, file);
        Some((id, bytes))
    }

    fn end_file(&self, id: u64, completed: bool) {
        let mut counters = lock(&self.counters);
        if counters.active.remove(&id).is_some() && completed {
            counters.entries_done += 1;
        }
    }

    fn entry_done(&self, _path: &str) {
        lock(&self.counters).entries_done += 1;
    }

    fn finalizing(&self, entries_done: u64) {
        let mut counters = lock(&self.counters);
        counters.entries_done = entries_done;
        counters.legacy_started = 0;
        counters.legacy_path.clear();
        counters.finalizing = true;
        drop(counters);
        // Even a short commit must be announced before the output is placed.
        self.shared.update(self.id, |entry| {
            self.snapshot(&mut entry.info);
            entry.info.speed = None;
            entry.info.eta_seconds = None;
        });
    }
}

impl Interaction for Ticket {
    fn password(&self, request: &PasswordRequest) -> Option<Password> {
        let reply = self.ask(|id| Question::Password {
            id,
            archive: request.archive.clone(),
            entry: request.entry.clone(),
            retry: request.retry,
        });
        match reply {
            Some(Reply::Password {
                password: Some(password),
            }) => Some(Password::new(password)),
            _ => None,
        }
    }

    fn conflict(&self, conflict: &Conflict) -> ConflictAnswer {
        let reply = self.ask(|id| Question::Conflict {
            id,
            path: conflict.path.clone(),
            existing_size: conflict.existing_size,
            existing_modified: conflict.existing_modified.map(|time| time.seconds),
            size: conflict.entry.size,
            modified: conflict.entry.modified.map(|time| time.seconds),
        });
        match reply {
            Some(Reply::Conflict { choice, all }) => match (choice, all) {
                (ConflictChoice::Skip, false) => ConflictAnswer::Skip,
                (ConflictChoice::Skip, true) => ConflictAnswer::SkipAll,
                (ConflictChoice::Overwrite, false) => ConflictAnswer::Overwrite,
                (ConflictChoice::Overwrite, true) => ConflictAnswer::OverwriteAll,
                (ConflictChoice::Rename, false) => ConflictAnswer::Rename,
                (ConflictChoice::Rename, true) => ConflictAnswer::RenameAll,
                (ConflictChoice::Cancel, _) => ConflictAnswer::Cancel,
            },
            // Nobody answered: the job was cancelled.
            _ => ConflictAnswer::Cancel,
        }
    }

    fn symlink(&self, link: &EntryMeta) -> bool {
        let reply = self.ask(|id| Question::Symlink {
            id,
            name: link.path.clone(),
            target: link.link_target.clone().unwrap_or_default(),
        });
        matches!(reply, Some(Reply::Symlink { create: true }))
    }
}

/// The speed of a job, from one tick to the next.
struct Meter {
    started: Instant,
    /// Time the job spent working: not paused, not waiting for an answer.
    worked: Duration,
    at: Instant,
    bytes: u64,
    /// Bytes a second, smoothed.
    speed: f64,
}

impl Meter {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            worked: Duration::ZERO,
            at: now,
            bytes: 0,
            speed: 0.0,
        }
    }

    /// Takes the count of bytes at this moment. `working` is false while
    /// the job stands still for a reason of its user.
    fn tick(&mut self, bytes: u64, working: bool) {
        let now = Instant::now();
        let passed = now.duration_since(self.at);
        if working && passed > Duration::ZERO {
            let lately = bytes.saturating_sub(self.bytes) as f64 / passed.as_secs_f64();
            self.speed = if self.worked == Duration::ZERO {
                lately
            } else {
                self.speed + (lately - self.speed) * SPEED_WEIGHT
            };
            self.worked += passed;
        }
        self.at = now;
        self.bytes = bytes;
    }

    fn speed(&self) -> Option<u64> {
        (self.speed >= 1.0).then_some(self.speed as u64)
    }

    fn eta(&self, done: u64, total: Option<u64>) -> Option<u64> {
        let left = total?.checked_sub(done)?;
        if left == 0 || self.worked < ETA_AFTER || self.speed < 1.0 {
            return None;
        }
        Some((left as f64 / self.speed).ceil() as u64)
    }
}

/// Brings the picture of a job up to its counters.
fn refresh(ticket: &Ticket, meter: &mut Meter) {
    let info = {
        let mut state = lock(&ticket.shared.state);
        let Some(entry) = state.jobs.get_mut(&ticket.id) else {
            return;
        };
        let working = entry.info.state == JobState::Running && entry.info.question.is_none();
        let before = entry.info.clone();
        let info = &mut entry.info;
        ticket.snapshot(info);
        meter.tick(info.bytes_done, working);
        info.elapsed_seconds = meter.worked.as_secs();
        if working && !info.finalizing {
            info.speed = meter.speed();
            info.eta_seconds = meter.eta(info.bytes_done, info.bytes_total);
        } else {
            info.speed = None;
            info.eta_seconds = None;
        }
        if *info == before {
            return;
        }
        info.clone()
    };
    ticket.shared.announce(&info);
}

/// The job queue. Cloning gives another handle to the same queue.
#[derive(Clone)]
pub struct Jobs {
    shared: Arc<Shared>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self::new()
    }
}

impl Jobs {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
                listener: Mutex::new(None),
                next_job: AtomicU64::new(1),
                next_question: AtomicU64::new(1),
            }),
        }
    }

    /// Sets the function called on every change of a job.
    pub fn set_listener(&self, listener: Listener) {
        *lock(&self.shared.listener) = Some(listener);
    }

    /// Jobs in the order they were added.
    pub fn list(&self) -> Vec<JobInfo> {
        let state = lock(&self.shared.state);
        state
            .order
            .iter()
            .filter_map(|id| state.jobs.get(id).map(|entry| entry.info.clone()))
            .collect()
    }

    pub fn get(&self, id: u64) -> Option<JobInfo> {
        lock(&self.shared.state)
            .jobs
            .get(&id)
            .map(|entry| entry.info.clone())
    }

    /// Whether any job is queued, running or paused.
    pub fn is_busy(&self) -> bool {
        lock(&self.shared.state)
            .jobs
            .values()
            .any(|entry| !entry.info.state.is_finished())
    }

    /// Adds a job; it starts when the ones before it are finished.
    pub fn spawn<F>(&self, kind: JobKind, archive: &str, target: Option<&str>, work: F) -> u64
    where
        F: FnOnce(&Arc<Ticket>) -> Result<Value> + Send + 'static,
    {
        self.spawn_for(None, kind, archive, target, work)
    }

    /// Adds a job, retaining its originating window from the first notice.
    pub fn spawn_for<F>(
        &self,
        owner: Option<String>,
        kind: JobKind,
        archive: &str,
        target: Option<&str>,
        work: F,
    ) -> u64
    where
        F: FnOnce(&Arc<Ticket>) -> Result<Value> + Send + 'static,
    {
        let id = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
        let control = Control::new();
        let info = JobInfo {
            id,
            owner,
            kind,
            archive: archive.to_owned(),
            target: target.map(str::to_owned),
            state: JobState::Queued,
            bytes_done: 0,
            bytes_total: None,
            entries_done: 0,
            entries_total: None,
            current: String::new(),
            file_bytes_done: 0,
            file_bytes_total: None,
            active_files: 0,
            elapsed_seconds: 0,
            finalizing: false,
            speed: None,
            eta_seconds: None,
            question: None,
            error: None,
            result: None,
        };
        {
            let mut state = lock(&self.shared.state);
            state.jobs.insert(
                id,
                Entry {
                    info: info.clone(),
                    control: control.clone(),
                    answer: None,
                },
            );
            state.order.push(id);
            state.waiting.push_back(id);
            prune(&mut state);
        }
        self.shared.announce(&info);

        let ticket = Arc::new(Ticket {
            id,
            shared: Arc::clone(&self.shared),
            control,
            bytes: AtomicU64::new(0),
            counters: Mutex::new(Counters::default()),
            asking: Mutex::new(()),
        });
        let spawned = thread::Builder::new()
            .name(format!("boxit-job-{id}"))
            .spawn(move || run(&ticket, work));
        if let Err(error) = spawned {
            finish(&self.shared, id, Err(Error::new("internal").detail(error)));
        }
        id
    }

    /// Asks a job to stop. A queued job never starts.
    pub fn cancel(&self, id: u64) {
        if let Some(entry) = lock(&self.shared.state).jobs.get(&id) {
            entry.control.cancel();
        }
        self.shared.changed.notify_all();
    }

    /// Asks every unfinished job to stop.
    pub fn cancel_all(&self) {
        for entry in lock(&self.shared.state).jobs.values() {
            entry.control.cancel();
        }
        self.shared.changed.notify_all();
    }

    /// Pauses or resumes a running job at its next checkpoint.
    pub fn set_paused(&self, id: u64, paused: bool) {
        self.shared.update(id, |entry| {
            // A pause click may arrive after the window has switched to
            // finalization. Always allow an earlier pause to be resumed.
            if paused && entry.info.finalizing {
                return;
            }
            let next = match (entry.info.state, paused) {
                (JobState::Running, true) => JobState::Paused,
                (JobState::Paused, false) => JobState::Running,
                _ => return,
            };
            entry.control.set_paused(paused);
            entry.info.state = next;
            if paused {
                entry.info.speed = None;
                entry.info.eta_seconds = None;
            }
        });
    }

    /// Hands the answer to the question a job waits with. `false` when the
    /// job has no such question any more, or the answer is to another kind
    /// of question.
    pub fn answer(&self, id: u64, question: u64, reply: Reply) -> bool {
        let state = lock(&self.shared.state);
        let Some(entry) = state.jobs.get(&id) else {
            return false;
        };
        match (&entry.info.question, &entry.answer) {
            (Some(asked), Some(sender)) if asked.id() == question && reply.fits(asked) => {
                sender.send(reply).is_ok()
            }
            _ => false,
        }
    }

    /// Removes finished jobs from the list.
    pub fn clear_finished(&self) {
        let mut state = lock(&self.shared.state);
        let State { jobs, order, .. } = &mut *state;
        jobs.retain(|_, entry| !entry.info.state.is_finished());
        order.retain(|id| jobs.contains_key(id));
    }

    /// Blocks until the job finishes and returns its final picture.
    pub fn wait(&self, id: u64) -> Option<JobInfo> {
        let mut state = lock(&self.shared.state);
        loop {
            let info = state.jobs.get(&id).map(|entry| entry.info.clone())?;
            if info.state.is_finished() {
                return Some(info);
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Drops the oldest finished jobs above the kept number.
fn prune(state: &mut State) {
    let State { jobs, order, .. } = state;
    let finished = |jobs: &HashMap<u64, Entry>, id: &u64| {
        jobs.get(id)
            .is_some_and(|entry| entry.info.state.is_finished())
    };
    let count = order.iter().filter(|id| finished(jobs, id)).count();
    let mut extra = count.saturating_sub(FINISHED_KEPT);
    order.retain(|id| {
        let dropped = extra > 0 && finished(jobs, id);
        if dropped {
            extra -= 1;
            jobs.remove(id);
        }
        !dropped
    });
}

/// Waits for the turn of a job. `false` means the job was cancelled while
/// it waited.
fn wait_turn(shared: &Shared, id: u64, control: &Control) -> bool {
    let mut state = lock(&shared.state);
    loop {
        if control.is_cancelled() {
            state.waiting.retain(|known| *known != id);
            return false;
        }
        if state.running.is_none() && state.waiting.front() == Some(&id) {
            state.waiting.pop_front();
            state.running = Some(id);
            return true;
        }
        state = shared
            .changed
            .wait_timeout(state, POLL)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn finish(shared: &Shared, id: u64, result: Result<Value>) {
    let info = {
        let mut state = lock(&shared.state);
        if state.running == Some(id) {
            state.running = None;
        }
        state.waiting.retain(|known| *known != id);
        let Some(entry) = state.jobs.get_mut(&id) else {
            shared.changed.notify_all();
            return;
        };
        let info = &mut entry.info;
        info.speed = None;
        info.eta_seconds = None;
        info.finalizing = false;
        info.question = None;
        match result {
            Ok(value) => {
                info.state = JobState::Done;
                info.result = Some(value);
            }
            Err(error) if error.is_cancelled() || entry.control.is_cancelled() => {
                info.state = JobState::Cancelled;
            }
            Err(error) => {
                info.state = JobState::Failed;
                info.error = Some(error);
            }
        }
        entry.answer = None;
        entry.info.clone()
    };
    shared.changed.notify_all();
    shared.announce(&info);
}

fn run<F>(ticket: &Arc<Ticket>, work: F)
where
    F: FnOnce(&Arc<Ticket>) -> Result<Value>,
{
    let shared = &ticket.shared;
    if !wait_turn(shared, ticket.id, &ticket.control) {
        finish(shared, ticket.id, Err(Error::cancelled()));
        return;
    }
    shared.update(ticket.id, |entry| entry.info.state = JobState::Running);
    let mut meter = Meter::new();
    let done = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        let ticker = scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                thread::park_timeout(TICK);
                refresh(ticket, &mut meter);
            }
        });
        // A panic stops the job, not the program.
        let result = panic::catch_unwind(AssertUnwindSafe(|| work(ticket)))
            .unwrap_or_else(|_| Err(Error::new("internal").detail("the operation panicked")));
        done.store(true, Ordering::Release);
        ticker.thread().unpark();
        result
    });
    if result.is_ok() {
        let mut counters = lock(&ticket.counters);
        let started = counters.legacy_started;
        counters.entries_done += started;
    }
    // The last tick may have come before the last bytes.
    refresh(ticket, &mut meter);
    tracing::debug!(
        job = ticket.id,
        seconds = meter.started.elapsed().as_secs_f64(),
        "a job has ended"
    );
    finish(shared, ticket.id, result);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use boxit_core::archive::FileProgress;
    use boxit_core::Timestamp;
    use serde_json::json;

    use super::*;

    /// Waits until the job shows a question and returns it.
    fn question(jobs: &Jobs, id: u64) -> Question {
        loop {
            let info = jobs.get(id).unwrap();
            assert!(!info.state.is_finished(), "the job ended without asking");
            if let Some(question) = info.question {
                return question;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_job_runs_and_reports() {
        let jobs = Jobs::new();
        let (sender, receiver) = channel();
        jobs.set_listener(Arc::new(move |info: &JobInfo| {
            let _ = sender.send(info.state);
        }));
        let id = jobs.spawn(JobKind::Test, "a.zip", None, |ticket| {
            let ctx = ticket.context(Budget::with_threads(2));
            ctx.progress.total(Some(20), Some(2));
            ctx.progress.entry("a");
            ctx.progress.advance(10);
            ctx.checkpoint()?;
            thread::sleep(Duration::from_millis(40));
            ctx.progress.entry("b");
            ctx.progress.advance(10);
            Ok(json!({ "files": 2 }))
        });
        // The listener runs on the job thread. Collect notices while the
        // job is still at work, then wait for it to finish.
        let mut states = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            states.extend(receiver.try_iter());
            if states.last() == Some(&JobState::Done) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let info = jobs.wait(id).unwrap();
        assert_eq!(info.state, JobState::Done);
        assert_eq!(info.owner, None);
        assert_eq!((info.kind, info.archive.as_str()), (JobKind::Test, "a.zip"));
        assert_eq!((info.bytes_done, info.bytes_total), (20, Some(20)));
        assert_eq!((info.entries_done, info.entries_total), (2, Some(2)));
        assert_eq!(info.current, "b");
        assert_eq!(info.result, Some(json!({ "files": 2 })));
        assert_eq!((info.speed, info.eta_seconds), (None, None));
        assert!(!jobs.is_busy());
        assert_eq!(states.first(), Some(&JobState::Queued));
        assert!(states.contains(&JobState::Running));
        assert_eq!(states.last(), Some(&JobState::Done));
        assert_eq!(jobs.list().len(), 1);
        jobs.clear_finished();
        assert_eq!(jobs.list(), []);
    }

    #[test]
    fn overlapping_files_keep_the_oldest_visible_and_count_each_byte_once() {
        let jobs = Jobs::new();
        let queue = jobs.clone();
        let id = jobs.spawn(JobKind::Extract, "a.zip", None, move |ticket| {
            let mut info = queue.get(ticket.id()).unwrap();
            ticket.total(None, Some(2));
            let mut first = FileProgress::new(ticket.as_ref(), "first", Some(10));
            let mut second = FileProgress::new(ticket.as_ref(), "second", None);
            thread::scope(|scope| {
                scope.spawn(|| first.advance(4));
                second.advance(7);
            });
            ticket.snapshot(&mut info);
            assert_eq!((info.active_files, info.entries_done), (2, 0));
            assert_eq!(info.current, "first");
            assert_eq!((info.file_bytes_done, info.file_bytes_total), (4, Some(10)));
            assert_eq!((info.bytes_done, info.bytes_total), (11, None));

            first.advance(6);
            first.finish();
            ticket.snapshot(&mut info);
            assert_eq!((info.active_files, info.entries_done), (1, 1));
            assert_eq!(info.current, "second");
            assert_eq!((info.file_bytes_done, info.file_bytes_total), (7, None));
            assert_eq!(info.bytes_done, 17);
            second.finish();
            ticket.snapshot(&mut info);
            assert_eq!((info.active_files, info.entries_done), (0, 2));
            assert_eq!(info.current, "");
            assert_eq!((info.file_bytes_done, info.file_bytes_total), (0, None));
            Ok(Value::Null)
        });
        let info = jobs.wait(id).unwrap();
        assert_eq!(info.state, JobState::Done);
        assert_eq!((info.bytes_done, info.entries_done), (17, 2));
    }

    #[test]
    fn the_originating_window_is_known_from_the_first_notice() {
        let jobs = Jobs::new();
        let (sender, receiver) = channel();
        jobs.set_listener(Arc::new(move |info| {
            if info.state == JobState::Queued {
                let _ = sender.send(serde_json::to_value(info).unwrap());
            }
        }));
        let id = jobs.spawn_for(
            Some(String::from("window-2")),
            JobKind::Create,
            "a.zip",
            None,
            |_| Ok(Value::Null),
        );
        let queued = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(queued["owner"], "window-2");
        assert_eq!(queued["fileBytesDone"], 0);
        assert_eq!(queued.get("fileBytesTotal"), Some(&Value::Null));
        assert_eq!(queued["activeFiles"], 0);
        assert_eq!(queued["elapsedSeconds"], 0);
        assert_eq!(queued["finalizing"], false);
        assert_eq!(jobs.wait(id).unwrap().owner.as_deref(), Some("window-2"));
    }

    #[test]
    fn failure_cancel_and_panic_are_told_apart() {
        let jobs = Jobs::new();
        let failed = jobs.spawn(JobKind::Extract, "a.zip", Some("out"), |_| {
            Err(Error::new("damaged"))
        });
        let info = jobs.wait(failed).unwrap();
        assert_eq!(info.state, JobState::Failed);
        assert_eq!(info.error, Some(Error::new("damaged")));
        assert_eq!(info.target.as_deref(), Some("out"));

        let (started, wait_started) = channel();
        let cancelled = jobs.spawn(JobKind::Extract, "a.zip", None, move |ticket| {
            let _ = started.send(());
            loop {
                ticket.control().checkpoint()?;
                thread::sleep(Duration::from_millis(5));
            }
        });
        wait_started.recv().unwrap();
        jobs.cancel(cancelled);
        let info = jobs.wait(cancelled).unwrap();
        assert_eq!((info.state, info.error), (JobState::Cancelled, None));

        let panicked = jobs.spawn(JobKind::Create, "a.zip", None, |_| panic!("boom"));
        let info = jobs.wait(panicked).unwrap();
        assert_eq!(info.state, JobState::Failed);
        assert_eq!(info.error.unwrap().code, "internal");
    }

    #[test]
    fn jobs_run_one_at_a_time_in_their_order() {
        let jobs = Jobs::new();
        let active = Arc::new(AtomicU64::new(0));
        let overlap = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::new()));
        let ids: Vec<u64> = (0..4)
            .map(|number| {
                let active = Arc::clone(&active);
                let overlap = Arc::clone(&overlap);
                let order = Arc::clone(&order);
                jobs.spawn(JobKind::Test, "a.zip", None, move |_| {
                    if active.fetch_add(1, Ordering::SeqCst) > 0 {
                        overlap.store(true, Ordering::SeqCst);
                    }
                    lock(&order).push(number);
                    thread::sleep(Duration::from_millis(20));
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(Value::Null)
                })
            })
            .collect();
        assert!(jobs.is_busy());
        for id in ids {
            assert_eq!(jobs.wait(id).unwrap().state, JobState::Done);
        }
        assert!(!overlap.load(Ordering::SeqCst));
        assert_eq!(*lock(&order), [0, 1, 2, 3]);
    }

    #[test]
    fn a_queued_job_can_be_cancelled() {
        let jobs = Jobs::new();
        let (release, wait_release) = channel::<()>();
        let first = jobs.spawn(JobKind::Test, "a.zip", None, move |_| {
            let _ = wait_release.recv();
            Ok(Value::Null)
        });
        let second = jobs.spawn(JobKind::Test, "b.zip", None, |_| Ok(Value::Null));
        let third = jobs.spawn(JobKind::Test, "c.zip", None, |_| Ok(Value::Null));
        jobs.cancel(second);
        assert_eq!(jobs.wait(second).unwrap().state, JobState::Cancelled);
        release.send(()).unwrap();
        assert_eq!(jobs.wait(first).unwrap().state, JobState::Done);
        assert_eq!(jobs.wait(third).unwrap().state, JobState::Done);
    }

    #[test]
    fn a_paused_job_waits_at_its_checkpoint() {
        let jobs = Jobs::new();
        let (started, wait_started) = channel();
        let steps = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&steps);
        let id = jobs.spawn(JobKind::Test, "a.zip", None, move |ticket| {
            let mut file = FileProgress::new(ticket.as_ref(), "partial", Some(10));
            file.advance(3);
            let _ = started.send(());
            for _ in 0..400 {
                ticket.control().checkpoint()?;
                counter.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(2));
            }
            Ok(Value::Null)
        });
        wait_started.recv().unwrap();
        // The job is running by now, or about to be.
        while jobs.get(id).unwrap().state != JobState::Running {
            thread::sleep(Duration::from_millis(2));
        }
        jobs.set_paused(id, true);
        assert_eq!(jobs.get(id).unwrap().state, JobState::Paused);
        thread::sleep(Duration::from_millis(50));
        let before = steps.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(80));
        let after = steps.load(Ordering::SeqCst);
        assert!(after <= before + 1, "{before} {after}");
        jobs.set_paused(id, false);
        assert_eq!(jobs.get(id).unwrap().state, JobState::Running);
        while steps.load(Ordering::SeqCst) <= after + 1 {
            thread::sleep(Duration::from_millis(2));
        }
        let info = jobs.wait(id).unwrap();
        assert_eq!(info.state, JobState::Done);
        assert_eq!((info.bytes_done, info.entries_done), (3, 0));
        assert_eq!((info.active_files, info.file_bytes_total), (0, None));
        assert!(!info.finalizing);
    }

    #[test]
    fn cancelling_wakes_a_paused_job() {
        let jobs = Jobs::new();
        let (started, wait_started) = channel();
        let id = jobs.spawn(JobKind::Test, "a.zip", None, move |ticket| {
            let _ = started.send(());
            loop {
                ticket.control().checkpoint()?;
                thread::sleep(Duration::from_millis(2));
            }
        });
        wait_started.recv().unwrap();
        while jobs.get(id).unwrap().state != JobState::Running {
            thread::sleep(Duration::from_millis(2));
        }
        jobs.set_paused(id, true);
        jobs.cancel(id);
        let info = jobs.wait(id).unwrap();
        assert_eq!(info.state, JobState::Cancelled);
    }

    #[test]
    fn a_job_asks_and_goes_on_with_the_answer() {
        let jobs = Jobs::new();
        let id = jobs.spawn(JobKind::Extract, "a.zip", Some("out"), |ticket| {
            let ctx = ticket.context(Budget::with_threads(1));
            let request = PasswordRequest {
                archive: String::from("a.zip"),
                entry: Some(String::from("secret.txt")),
                retry: true,
            };
            let password = ctx.interaction.password(&request);
            let conflict = Conflict {
                path: String::from("out/a.txt"),
                existing_size: 5,
                existing_modified: Some(Timestamp::from_seconds(100)),
                entry: EntryMeta::file("a.txt", 7),
            };
            let answer = ctx.interaction.conflict(&conflict);
            let link = ctx.interaction.symlink(&EntryMeta::symlink("l", "a.txt"));
            Ok(json!({
                "password": password.map(|password| password.expose().to_owned()),
                "conflict": format!("{answer:?}"),
                "link": link,
            }))
        });

        let asked = question(&jobs, id);
        thread::sleep(Duration::from_millis(250));
        let Question::Password {
            id: first,
            entry,
            retry,
            ..
        } = &asked
        else {
            panic!("{asked:?}");
        };
        assert_eq!((entry.as_deref(), *retry), (Some("secret.txt"), true));
        // An answer to another question, or of another kind, is not taken.
        let typed = || Reply::Password {
            password: Some(String::from("sesame")),
        };
        assert!(!jobs.answer(id, first + 100, typed()));
        assert!(!jobs.answer(id, *first, Reply::Symlink { create: true }));
        assert!(!jobs.answer(id + 100, *first, typed()));
        assert!(jobs.answer(id, *first, typed()));

        let asked = loop {
            match question(&jobs, id) {
                Question::Password { .. } => thread::sleep(Duration::from_millis(5)),
                other => break other,
            }
        };
        let Question::Conflict {
            id: second,
            path,
            existing_size,
            existing_modified,
            size,
            ..
        } = &asked
        else {
            panic!("{asked:?}");
        };
        assert_eq!(path, "out/a.txt");
        assert_eq!(
            (*existing_size, *existing_modified, *size),
            (5, Some(100), Some(7))
        );
        let reply = Reply::Conflict {
            choice: ConflictChoice::Rename,
            all: true,
        };
        assert!(jobs.answer(id, *second, reply));

        let asked = loop {
            match question(&jobs, id) {
                Question::Symlink { id, .. } => break id,
                _ => thread::sleep(Duration::from_millis(5)),
            }
        };
        assert!(jobs.answer(id, asked, Reply::Symlink { create: true }));

        let info = jobs.wait(id).unwrap();
        assert_eq!(info.question, None);
        assert_eq!(
            info.result,
            Some(json!({ "password": "sesame", "conflict": "RenameAll", "link": true }))
        );
    }

    #[test]
    fn a_job_that_is_cancelled_stops_waiting_for_its_answer() {
        let jobs = Jobs::new();
        let id = jobs.spawn(JobKind::Extract, "a.zip", None, |ticket| {
            let ctx = ticket.context(Budget::with_threads(1));
            let conflict = Conflict {
                path: String::from("a.txt"),
                existing_size: 0,
                existing_modified: None,
                entry: EntryMeta::file("a.txt", 0),
            };
            match ctx.interaction.conflict(&conflict) {
                ConflictAnswer::Cancel => Err(Error::cancelled()),
                other => Ok(json!(format!("{other:?}"))),
            }
        });
        question(&jobs, id);
        jobs.cancel(id);
        let info = jobs.wait(id).unwrap();
        assert_eq!((info.state, info.question), (JobState::Cancelled, None));
    }

    #[test]
    fn questions_and_answers_have_the_shape_the_window_expects() {
        let question = Question::Conflict {
            id: 3,
            path: String::from("a"),
            existing_size: 1,
            existing_modified: None,
            size: Some(2),
            modified: Some(4),
        };
        assert_eq!(
            serde_json::to_value(&question).unwrap(),
            json!({
                "kind": "conflict", "id": 3, "path": "a", "existingSize": 1,
                "existingModified": null, "size": 2, "modified": 4
            })
        );
        let reply: Reply =
            serde_json::from_value(json!({ "kind": "conflict", "choice": "overwrite" })).unwrap();
        assert!(
            reply
                == Reply::Conflict {
                    choice: ConflictChoice::Overwrite,
                    all: false
                }
        );
        let reply: Reply =
            serde_json::from_value(json!({ "kind": "password", "password": null })).unwrap();
        assert!(reply == Reply::Password { password: None });
    }

    #[test]
    fn the_time_left_follows_the_speed() {
        let mut meter = Meter::new();
        assert_eq!(meter.speed(), None);
        assert_eq!(meter.eta(0, Some(100)), None);
        // Ten seconds of work at a hundred bytes a second.
        meter.worked = Duration::from_secs(10);
        meter.speed = 100.0;
        assert_eq!(meter.speed(), Some(100));
        assert_eq!(meter.eta(400, Some(1000)), Some(6));
        assert_eq!(meter.eta(1000, Some(1000)), None);
        assert_eq!(meter.eta(2000, Some(1000)), None);
        assert_eq!(meter.eta(400, None), None);
        // A job that stands still keeps its speed and counts no time.
        let worked = meter.worked;
        meter.tick(5000, false);
        assert_eq!((meter.worked, meter.speed()), (worked, Some(100)));
        assert_eq!(meter.bytes, 5000);
        meter.tick(5100, true);
        assert!(meter.speed().is_some());
    }

    #[test]
    fn cancel_all_stops_every_unfinished_job_and_default_builds() {
        let jobs = Jobs::default();
        let (release, wait_release) = channel::<()>();
        let first = jobs.spawn(JobKind::Test, "a.zip", None, move |_| {
            let _ = wait_release.recv();
            Ok(Value::Null)
        });
        let second = jobs.spawn(JobKind::Test, "b.zip", None, |_| Ok(Value::Null));
        while jobs.get(first).unwrap().state != JobState::Running {
            thread::sleep(Duration::from_millis(2));
        }
        jobs.cancel_all();
        release.send(()).ok();
        assert!(matches!(
            jobs.wait(first).unwrap().state,
            JobState::Cancelled | JobState::Done
        ));
        assert_eq!(jobs.wait(second).unwrap().state, JobState::Cancelled);
        assert!(!jobs.answer(first, 1, Reply::Password { password: None }));
        jobs.set_paused(first, true);
        jobs.set_paused(9_999, false);
    }

    #[test]
    fn each_conflict_choice_maps_and_finalizing_resets_counters() {
        let jobs = Jobs::new();
        for (choice, all, expected) in [
            (ConflictChoice::Skip, false, "Skip"),
            (ConflictChoice::Skip, true, "SkipAll"),
            (ConflictChoice::Overwrite, false, "Overwrite"),
            (ConflictChoice::Overwrite, true, "OverwriteAll"),
            (ConflictChoice::Rename, false, "Rename"),
            (ConflictChoice::Cancel, false, "Cancel"),
        ] {
            let id = jobs.spawn(JobKind::Extract, "a.zip", None, move |ticket| {
                let ctx = ticket.context(Budget::with_threads(1));
                ctx.progress.total(Some(4), Some(1));
                ctx.progress.advance(4);
                ctx.progress.finalizing(1);
                ctx.progress.total(Some(8), Some(2));
                let conflict = Conflict {
                    path: String::from("a.txt"),
                    existing_size: 1,
                    existing_modified: None,
                    entry: EntryMeta::file("a.txt", 2),
                };
                Ok(json!(format!("{:?}", ctx.interaction.conflict(&conflict))))
            });
            let asked = question(&jobs, id);
            let Question::Conflict { id: qid, .. } = asked else {
                panic!("{asked:?}");
            };
            assert!(jobs.answer(id, qid, Reply::Conflict { choice, all }));
            let info = jobs.wait(id).unwrap();
            assert_eq!(info.state, JobState::Done, "{expected}");
            assert_eq!(info.result, Some(json!(expected)));
        }
    }

    fn finished(id: u64) -> JobInfo {
        JobInfo {
            id,
            owner: None,
            kind: JobKind::Test,
            archive: String::from("a.zip"),
            target: None,
            state: JobState::Done,
            bytes_done: 0,
            bytes_total: None,
            entries_done: 0,
            entries_total: None,
            current: String::new(),
            file_bytes_done: 0,
            file_bytes_total: None,
            active_files: 0,
            elapsed_seconds: 0,
            finalizing: false,
            speed: None,
            eta_seconds: None,
            question: None,
            error: None,
            result: None,
        }
    }

    #[test]
    fn old_finished_jobs_are_dropped_and_a_missing_one_cannot_be_finished() {
        let mut state = State::default();
        let total = FINISHED_KEPT + 2;
        for id in 1..=total as u64 {
            state.jobs.insert(
                id,
                Entry {
                    info: finished(id),
                    control: Control::new(),
                    answer: None,
                },
            );
            state.order.push(id);
        }
        prune(&mut state);
        assert_eq!(state.jobs.len(), FINISHED_KEPT);
        assert!(!state.jobs.contains_key(&1));
        assert!(state.jobs.contains_key(&(total as u64)));

        let jobs = Jobs::new();
        jobs.cancel(u64::MAX);
        finish(&jobs.shared, 404, Err(Error::new("internal")));
        assert_eq!(jobs.list().len(), 0);
        let ticket = Arc::new(Ticket {
            id: 7,
            shared: Arc::clone(&jobs.shared),
            control: Control::new(),
            bytes: AtomicU64::new(0),
            counters: Mutex::new(Counters::default()),
            asking: Mutex::new(()),
        });
        refresh(&ticket, &mut Meter::new());
    }

    #[test]
    fn a_cancelled_job_does_not_ask_and_a_finalizing_one_does_not_pause() {
        let jobs = Jobs::new();
        let id = jobs.spawn(JobKind::Extract, "a.zip", None, |ticket| {
            ticket.control().cancel();
            let ctx = ticket.context(Budget::with_threads(1));
            let request = PasswordRequest {
                archive: String::from("a.zip"),
                entry: None,
                retry: false,
            };
            assert!(ctx.interaction.password(&request).is_none());
            Err(Error::cancelled())
        });
        assert_eq!(jobs.wait(id).unwrap().state, JobState::Cancelled);

        let (started, wait_started) = channel();
        let id = jobs.spawn(JobKind::Extract, "b.zip", None, move |ticket| {
            let ctx = ticket.context(Budget::with_threads(1));
            ctx.progress.finalizing(1);
            let _ = started.send(());
            loop {
                ticket.control().checkpoint()?;
                thread::sleep(Duration::from_millis(5));
            }
        });
        wait_started.recv().unwrap();
        jobs.set_paused(id, true);
        let info = jobs.get(id).unwrap();
        assert_eq!(info.state, JobState::Running);
        assert!(info.finalizing);
        jobs.cancel(id);
        assert_eq!(jobs.wait(id).unwrap().state, JobState::Cancelled);
    }

    #[test]
    fn dropping_the_question_cancels_the_wait_for_an_answer() {
        let jobs = Jobs::new();
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let id = jobs.spawn(JobKind::Extract, "a.zip", None, move |ticket| {
            let ctx = ticket.context(Budget::with_threads(1));
            let request = PasswordRequest {
                archive: String::from("a.zip"),
                entry: None,
                retry: false,
            };
            assert!(ctx.interaction.password(&request).is_none());
            flag.store(true, Ordering::SeqCst);
            Ok(Value::Null)
        });
        question(&jobs, id);
        lock(&jobs.shared.state).jobs.remove(&id);
        while !done.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(TICK + Duration::from_millis(50));
        assert!(jobs.get(id).is_none());
    }
}
