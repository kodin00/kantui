//! Optional two-way sync with a todo Worker.
//!
//! A background thread runs [`round`]s against the server on a copy of the board and reports
//! [`Change`]s. The UI thread applies them to the real board, which may have been edited in
//! the meantime, and is the only one that saves it.

use crate::model::{
    normalize_task_title, unix_now, Board, Column, Link, Task, Tombstone, DONE_TTL_SECS,
};
use anyhow::{bail, Context, Result};
use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers},
    terminal::{disable_raw_mode, enable_raw_mode},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env, fmt, fs,
    io::{self, IsTerminal, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use ureq::http::{header, HeaderValue, Method, Request, Uri};

const DEBOUNCE: Duration = Duration::from_secs(1);
const INTERVAL: Duration = Duration::from_secs(60);
const MAX_BACKOFF_SECS: u64 = 600;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 1000;
/// The Worker counts titles in UTF-16 code units.
const MAX_TITLE_UNITS: usize = 160;

// ── server records ────────────────────────────────────────────────────────────

/// A todo as the Worker returns it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Record {
    pub id: String,
    pub title: String,
    pub completed: bool,
    /// Older Workers know neither of these.
    pub going: Option<bool>,
    pub position: Option<i64>,
    pub updated_at: String,
}

impl Record {
    fn link(&self) -> Link {
        Link {
            id: self.id.clone(),
            title: self.title.clone(),
            completed: self.completed,
            going: self.going,
            position: self.position,
        }
    }

    fn column(&self) -> Column {
        Column::of(self.completed, self.going == Some(true))
    }

    /// When a completed todo was finished, as far as the server knows.
    fn done_at(&self, now: u64) -> u64 {
        parse_utc(&self.updated_at).map_or(now, |at| at.min(now))
    }

    /// Finished long enough ago that DONE would have been cleaned up already.
    fn is_old(&self, now: u64) -> bool {
        self.completed && now - self.done_at(now) >= DONE_TTL_SECS
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    Status(u16),
    Unreachable(&'static str),
    Invalid,
}

impl ApiError {
    /// The server refused this one request; others may still work.
    fn is_rejection(&self) -> bool {
        matches!(self, ApiError::Status(400 | 413 | 415 | 422))
    }
}

impl std::error::Error for ApiError {}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ApiError::Status(401) => write!(f, "the server rejected the key"),
            ApiError::Status(403) => write!(f, "this key can only read, use the write key"),
            ApiError::Status(status) => write!(f, "the server answered HTTP {status}"),
            ApiError::Unreachable(reason) => write!(f, "{reason}"),
            ApiError::Invalid => write!(f, "the server sent an unexpected response"),
        }
    }
}

/// The fields of a todo to set. Fields the Worker may not know are only sent to one that
/// returned them before.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Edit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub going: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
}

/// The Worker's todo API. `None` always means the server confirmed the todo is gone.
pub trait Api {
    /// Every todo, newest first. Paging can miss some, so absence proves nothing.
    fn list(&self) -> Result<Vec<Record>, ApiError>;
    fn get(&self, id: &str) -> Result<Option<Record>, ApiError>;
    /// New todos are always open.
    fn create(&self, todo: &Edit) -> Result<Record, ApiError>;
    fn update(&self, id: &str, edit: &Edit) -> Result<Option<Record>, ApiError>;
    fn delete(&self, id: &str) -> Result<(), ApiError>;
}

// ── merging ───────────────────────────────────────────────────────────────────

/// The form in which titles are stored, sent and compared. It combines the Worker's
/// whitespace rules with Kantui's `[PROJECT]` spelling, so a title that differs only in those
/// is not an edit. Control characters never get through to the terminal.
fn canonical_title(title: &str) -> String {
    let clean = title
        .split(|ch: char| ch.is_whitespace() || ch.is_control() || ch == '\u{feff}')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        return "(untitled)".to_string();
    }
    match normalize_task_title(&clean) {
        Some((title, _)) => title,
        None => clean,
    }
}

fn same_title(a: &str, b: &str) -> bool {
    a == b || canonical_title(a) == canonical_title(b)
}

/// The title to send, or `None` if the Worker would refuse its length.
fn wire_title(title: &str) -> Option<String> {
    let title = canonical_title(title);
    (title.encode_utf16().count() <= MAX_TITLE_UNITS).then_some(title)
}

fn is_done(task: &Task) -> bool {
    task.column == Column::Done
}

fn is_going(task: &Task) -> bool {
    task.column == Column::Going
}

fn title_edited(task: &Task) -> bool {
    match &task.link {
        Some(link) => !same_title(&task.title, &link.title),
        None => true,
    }
}

fn is_too_long(task: &Task) -> bool {
    title_edited(task) && wire_title(&task.title).is_none()
}

/// Whether the board holds changes that a round could send.
pub fn has_unsent(board: &Board) -> bool {
    !board.tombstones().is_empty()
        || board.tasks.iter().any(|task| {
            task.is_moved() || task.is_reordered() || (title_edited(task) && !is_too_long(task))
        })
}

/// Something a round learned. Applying it never overwrites an edit the round did not know of.
#[derive(Debug, Clone)]
pub enum Change {
    /// The server created this todo for a task.
    Created { task_id: u64, record: Record },
    /// The current state of a linked todo. Local values that still equal `seen` are settled
    /// and follow the record; any other value is a newer edit and stays.
    Merged {
        task_id: u64,
        seen: Link,
        record: Record,
    },
    /// The server confirmed that a linked todo no longer exists.
    Gone { task_id: u64, id: String },
    /// A todo that no task is linked to.
    Found(Record),
    /// A tombstone is dealt with.
    Settled(String),
}

impl Change {
    pub fn apply(&self, board: &mut Board, now: u64) {
        let find = |board: &Board, task_id| board.tasks.iter().position(|t| t.id == task_id);
        match self {
            Change::Created { task_id, record } => match find(board, *task_id) {
                Some(index) if board.tasks[index].link.is_none() => {
                    let task = &mut board.tasks[index];
                    task.position = record.position;
                    task.link = Some(record.link());
                }
                // Deleted, or linked to another todo, while the request was in flight.
                _ => board.add_tombstone(&record.id, record.completed),
            },
            Change::Merged {
                task_id,
                seen,
                record,
            } => {
                let Some(index) = find(board, *task_id) else {
                    return;
                };
                let link = board.tasks[index].link.as_ref();
                if link.is_some_and(|link| link.id == record.id) {
                    follow(board, index, seen, record, now);
                }
            }
            Change::Gone { task_id, id } => {
                let Some(index) = find(board, *task_id) else {
                    return;
                };
                let task = &mut board.tasks[index];
                match &task.link {
                    Some(link) if link.id == *id => {
                        if title_edited(task) || task.is_moved() {
                            // Unsent edits win over the deletion: upload it again. A new
                            // position is not worth that, it may only have made room.
                            task.link = None;
                        } else {
                            board.tasks.remove(index);
                        }
                    }
                    _ => {}
                }
            }
            Change::Found(record) => {
                let linked = |task: &Task| (task.link.as_ref()).is_some_and(|l| l.id == record.id);
                if record.is_old(now)
                    || board.tasks.iter().any(linked)
                    || board.tombstones().iter().any(|t| t.id == record.id)
                {
                    return;
                }
                let twin = (board.tasks.iter().enumerate())
                    .filter(|(_, task)| {
                        task.link.is_none()
                            && is_done(task) == record.completed
                            && same_title(&task.title, &record.title)
                    })
                    .min_by_key(|(_, task)| task.column != record.column())
                    .map(|(index, _)| index);
                if let Some(index) = twin {
                    let seen = Link {
                        title: board.tasks[index].title.clone(),
                        // Started on either side means started.
                        going: Some(false),
                        ..record.link()
                    };
                    follow(board, index, &seen, record, now);
                    return;
                }
                board.tasks.push(Task {
                    id: board.next_id,
                    title: canonical_title(&record.title),
                    column: record.column(),
                    done_at: record.completed.then(|| record.done_at(now)),
                    position: record.position,
                    link: Some(record.link()),
                });
                board.next_id = board.next_id.saturating_add(1);
                board.place(board.tasks.len() - 1);
            }
            Change::Settled(id) => {
                if let Some(sync) = &mut board.sync {
                    sync.tombstones.retain(|tombstone| tombstone.id != *id);
                }
            }
        }
    }
}

/// Links a task to a record and takes over the fields that still equal `seen`.
fn follow(board: &mut Board, index: usize, seen: &Link, record: &Record, now: u64) {
    let task = &mut board.tasks[index];
    if same_title(&task.title, &seen.title) {
        task.title = canonical_title(&record.title);
    }

    let mut completed = is_done(task);
    if completed == seen.completed {
        completed = record.completed;
    }
    let mut going = is_going(task);
    if Some(going) == seen.going {
        going = record.going.unwrap_or(going);
    }
    let column = Column::of(completed, going);
    let mut relocated = column != task.column;
    if relocated {
        task.column = column;
        task.done_at = completed.then(|| record.done_at(now));
    }

    let ordered = (task.link.as_ref()).is_some_and(|link| link.position.is_some());
    if !ordered {
        // The first position the server reports. The task stays where the user sees it, and
        // `rank` works out which positions have to change for that.
        task.position = record.position;
    } else if record.position.is_some() && task.position == seen.position {
        relocated |= task.position != record.position;
        task.position = record.position;
    }
    task.link = Some(record.link());
    if relocated {
        board.place(index);
    }
}

/// Sends a linked task's edits and returns what the board has to take in, if anything.
/// `record` is the todo's current state.
fn push(api: &impl Api, task: &Task, mut record: Record) -> Result<Option<Change>, ApiError> {
    let Some(link) = &task.link else {
        return Ok(None);
    };
    let (done, going) = (is_done(task), is_going(task));
    let done_edited = done != link.completed;
    let stays_open = !(if done_edited { done } else { record.completed });
    let edit = Edit {
        title: (title_edited(task) && !same_title(&task.title, &record.title))
            .then(|| wire_title(&task.title))
            .flatten(),
        completed: (done_edited && done != record.completed).then_some(done),
        // A task that was in GOING before the server knew about it is news to the server. A
        // task finished on either side is finished, whoever else started it.
        going: record.going.and_then(|remote| {
            let edited = going != link.going.unwrap_or(false);
            (stays_open && edited && going != remote).then_some(going)
        }),
        position: task.position.filter(|_| {
            task.is_reordered() && record.position.is_some() && record.position != task.position
        }),
    };
    let sent = edit != Edit::default();
    if sent {
        record = match api.update(&link.id, &edit)? {
            Some(record) => record,
            None => {
                return Ok(Some(Change::Gone {
                    task_id: task.id,
                    id: link.id.clone(),
                }))
            }
        };
    }
    // Whatever the server made of an edit settles it, or it would be sent forever.
    Ok((sent || record.link() != *link).then(|| Change::Merged {
        task_id: task.id,
        seen: Link {
            id: link.id.clone(),
            // A title that cannot be sent stays an unsent edit.
            title: match is_too_long(task) {
                true => link.title.clone(),
                false => task.title.clone(),
            },
            completed: done,
            going: Some(going),
            position: task.position,
        },
        record,
    }))
}

/// One pass over everything: fetch, then push. `board` is a copy that follows along.
/// A rejected request skips only its own task; any other error ends the round.
pub fn round(
    api: &impl Api,
    mut board: Board,
    now: u64,
    report: &mut dyn FnMut(Change),
) -> Result<(), ApiError> {
    let mut emit = |board: &mut Board, change: Change| {
        change.apply(board, now);
        report(change);
    };
    let mut rejection = None;
    // Tasks that turn out to be deleted remotely but edited here wait for the next round, once
    // the real board has dropped the link too.
    let unlinked: Vec<u64> = (board.tasks.iter())
        .filter(|task| task.link.is_none())
        .map(|task| task.id)
        .collect();

    let mut records = api.list()?;
    let index: HashMap<String, Record> = (records.iter().cloned())
        .map(|record| (record.id.clone(), record))
        .collect();
    let look_up = |id: &str| match index.get(id) {
        Some(record) => Ok(Some(record.clone())),
        None => api.get(id),
    };

    for Tombstone { id, completed } in board.tombstones().to_vec() {
        let remote = look_up(&id)?;
        // A finished task that was reopened elsewhere comes back instead of being deleted.
        let reopened = completed && remote.as_ref().is_some_and(|record| !record.completed);
        if remote.is_some() && !reopened {
            api.delete(&id)?;
            records.retain(|record| record.id != id);
        }
        emit(&mut board, Change::Settled(id));
    }

    for task in board.tasks.clone() {
        let Some(link) = &task.link else {
            continue;
        };
        let Some(record) = look_up(&link.id)? else {
            let id = link.id.clone();
            emit(
                &mut board,
                Change::Gone {
                    task_id: task.id,
                    id,
                },
            );
            continue;
        };
        match push(api, &task, record) {
            Ok(Some(change)) => emit(&mut board, change),
            Ok(None) => {}
            Err(error) if error.is_rejection() => rejection = Some(error),
            Err(error) => return Err(error),
        }
    }

    let linked: HashSet<String> = (board.tasks.iter())
        .filter_map(|task| task.link.as_ref().map(|link| link.id.clone()))
        .collect();
    // Oldest first, since new tasks go to the bottom of a column.
    for record in records.into_iter().rev() {
        if !linked.contains(&record.id) && !record.is_old(now) {
            emit(&mut board, Change::Found(record));
        }
    }

    board.rank();
    for task_id in unlinked {
        let find = |board: &Board| board.tasks.iter().find(|task| task.id == task_id).cloned();
        let Some(task) = find(&board).filter(|task| task.link.is_none()) else {
            continue;
        };
        let Some(title) = wire_title(&task.title) else {
            continue;
        };
        // Only a server that is known to keep an order gets to hear about it. Any other one
        // puts new todos last, which is right too since they go out from top to bottom.
        let todo = Edit {
            title: Some(title),
            going: (task.position.is_some() && is_going(&task)).then_some(true),
            position: task.position,
            ..Edit::default()
        };
        let result = api.create(&todo).and_then(|record| {
            let created = record.clone();
            emit(&mut board, Change::Created { task_id, record });
            match find(&board) {
                Some(task) => push(api, &task, created),
                None => Ok(None),
            }
        });
        match result {
            Ok(Some(change)) => emit(&mut board, change),
            Ok(None) => {}
            Err(error) if error.is_rejection() => rejection = Some(error),
            Err(error) => return Err(error),
        }
    }
    rejection.map_or(Ok(()), Err)
}

/// Parses the Worker's fixed `2026-01-31T09:30:00.000Z` timestamps into Unix seconds.
fn parse_utc(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if !text.is_ascii()
        || bytes.len() < 20
        || !matches!(bytes[19], b'.' | b'Z')
        || bytes.last() != Some(&b'Z')
        || separators.iter().any(|(at, ch)| bytes[*at] != *ch)
    {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<u64> {
        let digits = &text[from..to];
        digits.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
        digits.parse().ok()
    };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Count from March so the leap day comes last.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day - 1;
    Some((days - 719_468) * 86_400 + hour * 3600 + minute * 60 + second)
}

// ── background thread ─────────────────────────────────────────────────────────

pub enum Update {
    Change(Change),
    Finished(Result<(), ApiError>),
    /// The thread is gone.
    Stopped,
}

/// The UI's handle on the sync thread, and the schedule it follows.
pub struct Syncer {
    rounds: Sender<Board>,
    updates: Receiver<Update>,
    /// Changes waiting for a moment when the board may move.
    pub queue: Vec<Change>,
    pub notice: Option<String>,
    pub busy: bool,
    /// Failed rounds in a row.
    pub failures: u32,
    next_at: Instant,
    last_error: Option<ApiError>,
    too_long: usize,
}

impl Syncer {
    pub fn start(api: impl Api + Send + 'static) -> Result<Self> {
        let (rounds, boards) = mpsc::channel::<Board>();
        let (reports, updates) = mpsc::channel();
        thread::Builder::new()
            .name("sync".to_string())
            .spawn(move || {
                for board in boards {
                    let result = round(&api, board, unix_now(), &mut |change| {
                        let _ = reports.send(Update::Change(change));
                    });
                    if reports.send(Update::Finished(result)).is_err() {
                        break;
                    }
                }
            })
            .context("could not start the sync thread")?;
        Ok(Self {
            rounds,
            updates,
            queue: Vec::new(),
            notice: None,
            busy: false,
            failures: 0,
            next_at: Instant::now(),
            last_error: None,
            too_long: 0,
        })
    }

    pub fn is_due(&self) -> bool {
        !self.busy && Instant::now() >= self.next_at
    }

    pub fn start_round(&mut self, board: &Board) {
        self.busy = self.rounds.send(board.clone()).is_ok();
    }

    pub fn receive(&mut self) -> Option<Update> {
        match self.updates.try_recv() {
            Ok(update) => Some(update),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Update::Stopped),
        }
    }

    /// Called after every save: sends new edits soon, unless the server is failing.
    pub fn touch(&mut self, board: &Board) {
        if self.failures == 0 && has_unsent(board) {
            self.next_at = Instant::now() + DEBOUNCE;
        }
    }

    pub fn finish_round(&mut self, result: Result<(), ApiError>, board: &Board) {
        self.busy = false;
        let error = result.err();
        let delay = match &error {
            None if has_unsent(board) => DEBOUNCE,
            None => INTERVAL,
            Some(_) => {
                let secs = 10u64 << self.failures.min(10);
                Duration::from_secs(secs.min(MAX_BACKOFF_SECS))
            }
        };
        self.next_at = Instant::now() + delay;
        self.failures = match &error {
            Some(_) => self.failures.saturating_add(1),
            None => 0,
        };

        let too_long = board.tasks.iter().filter(|task| is_too_long(task)).count();
        if error != self.last_error {
            self.notice = Some(match &error {
                Some(error) => format!("sync: {error}"),
                None => "sync works again".to_string(),
            });
        } else if too_long > self.too_long {
            self.notice = Some(format!(
                "sync: titles over {MAX_TITLE_UNITS} characters stay on this device"
            ));
        }
        self.too_long = too_long;
        self.last_error = error;
    }
}

// ── HTTP ──────────────────────────────────────────────────────────────────────

pub struct HttpApi {
    config: Config,
    agent: ureq::Agent,
}

impl HttpApi {
    pub fn new(config: Config) -> Self {
        // Fails only if a provider is already installed, which is just as good. The
        // deprecation is only about ring lacking post-quantum key exchange.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let builder = ureq::Agent::config_builder()
            // Only the tests' loopback server speaks plain HTTP.
            .https_only(!cfg!(test))
            // The key must not follow a redirect to another host.
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .user_agent("kantui");
        #[cfg(test)]
        let builder = builder.proxy(None);
        Self {
            config,
            agent: builder.build().into(),
        }
    }

    /// Checks that the server answers and accepts the key.
    fn check(&self) -> Result<(), ApiError> {
        self.page(1, 0).map(|_| ())
    }

    fn page(&self, limit: usize, offset: usize) -> Result<Page, ApiError> {
        let path = format!("?limit={limit}&offset={offset}");
        let (status, body) = self.send(Method::GET, &path, None)?;
        let page: Page = decode(status, 200, &body)?;
        match page.todos.iter().all(|record| is_todo_id(&record.id)) {
            true => Ok(page),
            false => Err(ApiError::Invalid),
        }
    }

    fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Edit>,
    ) -> Result<(u16, Vec<u8>), ApiError> {
        let mut key = HeaderValue::from_str(&format!("Bearer {}", self.config.key))
            .map_err(|_| ApiError::Status(401))?;
        key.set_sensitive(true);
        let request = Request::builder()
            .method(method)
            .uri(format!("{}/api/todos{path}", self.config.url))
            .header(header::AUTHORIZATION, key);
        let response = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(serde_json::json!(body).to_string())
                .map_err(ureq::Error::from)
                .and_then(|request| self.agent.run(request)),
            None => request
                .body(())
                .map_err(ureq::Error::from)
                .and_then(|request| self.agent.run(request)),
        };
        let mut response = response.map_err(describe)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(describe)?;
        Ok((status, body))
    }

    fn send_item(
        &self,
        method: Method,
        id: &str,
        body: Option<&Edit>,
    ) -> Result<Option<(u16, Vec<u8>)>, ApiError> {
        if !is_todo_id(id) {
            return Err(ApiError::Invalid);
        }
        let (status, body) = self.send(method, &format!("/{id}"), body)?;
        // Tasks get deleted over this, so any other 404 (a proxy, a broken deploy) is an error.
        let gone = status == 404
            && serde_json::from_slice::<serde_json::Value>(&body)
                .is_ok_and(|body| body["error"] == "Task not found");
        Ok((!gone).then_some((status, body)))
    }
}

impl Api for HttpApi {
    fn list(&self) -> Result<Vec<Record>, ApiError> {
        let mut records: Vec<Record> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut offset = 0;
        for _ in 0..MAX_PAGES {
            let page = self.page(PAGE_SIZE, offset)?;
            for record in page.todos {
                // A todo can show up twice when the list shifts between pages.
                match seen.get(&record.id) {
                    Some(index) => records[*index] = record,
                    None => {
                        seen.insert(record.id.clone(), records.len());
                        records.push(record);
                    }
                }
            }
            match page.next_offset {
                None => return Ok(records),
                Some(next) if next > offset => offset = next,
                Some(_) => break,
            }
        }
        Err(ApiError::Invalid)
    }

    fn get(&self, id: &str) -> Result<Option<Record>, ApiError> {
        self.send_item(Method::GET, id, None)?
            .map(|(status, body)| decode_record(status, 200, &body))
            .transpose()
    }

    fn create(&self, todo: &Edit) -> Result<Record, ApiError> {
        let (status, body) = self.send(Method::POST, "", Some(todo))?;
        decode_record(status, 201, &body)
    }

    fn update(&self, id: &str, edit: &Edit) -> Result<Option<Record>, ApiError> {
        self.send_item(Method::PATCH, id, Some(edit))?
            .map(|(status, body)| decode_record(status, 200, &body))
            .transpose()
    }

    fn delete(&self, id: &str) -> Result<(), ApiError> {
        match self.send_item(Method::DELETE, id, None)? {
            None | Some((204, _)) => Ok(()),
            Some((status, _)) => Err(ApiError::Status(status)),
        }
    }
}

#[derive(Deserialize)]
struct Page {
    todos: Vec<Record>,
    next_offset: Option<usize>,
}

fn decode<T: serde::de::DeserializeOwned>(
    status: u16,
    expected: u16,
    body: &[u8],
) -> Result<T, ApiError> {
    if status != expected {
        return Err(ApiError::Status(status));
    }
    serde_json::from_slice(body).map_err(|_| ApiError::Invalid)
}

fn decode_record(status: u16, expected: u16, body: &[u8]) -> Result<Record, ApiError> {
    let record: Record = decode(status, expected, body)?;
    match is_todo_id(&record.id) {
        true => Ok(record),
        false => Err(ApiError::Invalid),
    }
}

/// Ids end up in request paths, so only the Worker's own format is accepted.
fn is_todo_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

/// Fixed wording only: nothing from the server or the request ends up on screen.
fn describe(error: ureq::Error) -> ApiError {
    match error {
        ureq::Error::Timeout(_) => ApiError::Unreachable("the server took too long"),
        ureq::Error::HostNotFound => ApiError::Unreachable("the server was not found"),
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => {
            ApiError::Unreachable("no secure connection to the server")
        }
        ureq::Error::BodyExceedsLimit(_) => ApiError::Invalid,
        _ => ApiError::Unreachable("could not reach the server"),
    }
}

// ── configuration ─────────────────────────────────────────────────────────────

/// Deliberately not `Debug`, so the key cannot be printed by accident.
#[derive(Serialize, Deserialize)]
pub struct Config {
    pub url: String,
    key: String,
}

impl Config {
    fn new(url: &str, key: &str) -> Result<Self> {
        let key = key.trim();
        let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
        if !(20..=128).contains(&key.len()) || !key.bytes().all(allowed) {
            bail!("the key must be 20 to 128 letters, digits, - or _");
        }
        Ok(Self {
            url: normalize_url(url)?,
            key: key.to_string(),
        })
    }

    /// The active configuration and where it comes from, or `None` if sync is off.
    pub fn load() -> Result<Option<(Self, &'static str)>> {
        let var = |name| env::var(name).ok().filter(|value| !value.is_empty());
        match (var("KANTUI_SYNC_URL"), var("KANTUI_SYNC_KEY")) {
            (Some(url), Some(key)) => Ok(Some((Self::new(&url, &key)?, "environment"))),
            // Never pair a saved key with some other server.
            (Some(_), None) | (None, Some(_)) => {
                bail!("set both KANTUI_SYNC_URL and KANTUI_SYNC_KEY, or neither")
            }
            (None, None) => Ok(Self::read(&config_path()?)?.map(|config| (config, "saved"))),
        }
    }

    fn read(path: &Path) -> Result<Option<Self>> {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()))
            }
        };
        // The parser's message may quote the file, so it is dropped.
        let Ok(config) = serde_json::from_slice::<Self>(&contents) else {
            bail!("{} is damaged, run kantui sync setup", path.display());
        };
        Self::new(&config.url, &config.key).map(Some)
    }

    /// Writes a private file next to the final one, so the key is never readable by others.
    fn write(&self, path: &Path) -> Result<()> {
        let save = || -> io::Result<()> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let temp_path = path.with_extension("json.tmp");
            if let Err(error) = fs::remove_file(&temp_path) {
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)?;
            file.write_all(&serde_json::to_vec_pretty(self)?)?;
            fs::rename(&temp_path, path)
        };
        save().with_context(|| format!("could not write {}", path.display()))
    }
}

fn config_path() -> Result<PathBuf> {
    let base = dirs::config_dir().context("could not find a user config directory")?;
    Ok(base.join("kantui").join("sync.json"))
}

/// Accepts a plain HTTPS base URL and spells it one way, so it can identify the server.
fn normalize_url(input: &str) -> Result<String> {
    let input = input.trim();
    let example = "use an address like https://todo.example.workers.dev";
    if input.contains(['@', '?', '#', '\\']) {
        bail!("the URL cannot contain a login, query or fragment; {example}");
    }
    let Ok(uri) = input.parse::<Uri>() else {
        bail!("that is not a URL; {example}");
    };
    if uri.scheme_str() != Some("https") {
        bail!("the URL must start with https://; {example}");
    }
    let Some(authority) = uri.authority().filter(|a| !a.host().is_empty()) else {
        bail!("the URL has no host; {example}");
    };
    let authority = authority.as_str().to_lowercase();
    let host = authority.strip_suffix(":443").unwrap_or(&authority);
    Ok(format!(
        "https://{host}{}",
        uri.path().trim_end_matches('/')
    ))
}

// ── commands ──────────────────────────────────────────────────────────────────

pub fn setup() -> Result<()> {
    if !io::stdin().is_terminal() {
        bail!("Run this in a terminal, or set KANTUI_SYNC_URL and KANTUI_SYNC_KEY");
    }
    print!("Worker URL, like https://todo.example.workers.dev: ");
    io::stdout().flush()?;
    let mut url = String::new();
    io::stdin().read_line(&mut url)?;
    let url = normalize_url(&url)?;

    println!("A read key is not enough: it cannot send your changes.");
    print!("Write key (hidden): ");
    io::stdout().flush()?;
    let key = read_hidden()?;
    println!();
    let Some(key) = key else {
        bail!("Cancelled, nothing was saved");
    };

    let api = HttpApi::new(Config::new(&url, &key)?);
    println!("Checking {url} ...");
    api.check().context("Nothing was saved")?;
    let path = config_path()?;
    api.config.write(&path)?;
    println!("Sync is on. The key is in {}", path.display());
    Ok(())
}

pub fn status() -> Result<()> {
    let Some((config, source)) = Config::load()? else {
        println!("Sync is off. Turn it on with: kantui sync setup");
        return Ok(());
    };
    println!("Sync is on ({source} settings)");
    println!("Server: {}", config.url);
    match HttpApi::new(config).check() {
        Ok(()) => println!("Connection: ok"),
        Err(error) => println!("Connection: {error}"),
    }
    Ok(())
}

pub fn off() -> Result<()> {
    let path = config_path()?;
    match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("could not remove {}", path.display()));
        }
        _ => println!("Sync is off. Your tasks stay on this device and on the server."),
    }
    if matches!(Config::load(), Err(_) | Ok(Some(_))) {
        println!("KANTUI_SYNC_URL and KANTUI_SYNC_KEY are still set; unset them too.");
    }
    Ok(())
}

/// Reads a line without showing it. `None` if the user cancelled.
fn read_hidden() -> Result<Option<String>> {
    struct RawMode;
    impl Drop for RawMode {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
        }
    }
    enable_raw_mode().context("Could not hide the key")?;
    let _raw = RawMode;
    let mut input = String::new();
    loop {
        let Event::Key(key) = event::read()? else {
            continue;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => return Ok(Some(input)),
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c' | 'd') if ctrl => return Ok(None),
            KeyCode::Char('u') if ctrl => input.clear(),
            KeyCode::Char(ch) if !ctrl => input.push(ch),
            KeyCode::Backspace => {
                input.pop();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Mode};
    use crossterm::event::KeyEvent;
    use std::{
        io::{BufRead, BufReader, Read},
        net::{TcpListener, TcpStream},
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Mutex, MutexGuard,
        },
    };

    const URL: &str = "https://todo.example.workers.dev";
    const KEY: &str = "test-key-test-key-test-key";
    const STEP: i64 = 1 << 20;
    const TODAY: &str = "2026-01-10T00:00:00.000Z";
    const LONG_AGO: &str = "2025-01-10T00:00:00.000Z";

    fn now() -> u64 {
        parse_utc(TODAY).unwrap() + 60
    }

    // ── a Worker in memory ────────────────────────────────────────────────────

    #[derive(Default)]
    struct State {
        todos: Vec<Record>,
        next_id: u64,
        /// Left out of lists, like a row that paging skipped.
        hidden: Option<String>,
        error: Option<ApiError>,
        /// Every request that was not a read.
        writes: Vec<String>,
        delay: Duration,
        /// Behaves like a Worker from before `going` and `position`.
        old: bool,
        /// Results reach the board one by one, with a save after each.
        trickle: bool,
    }

    impl State {
        fn show(&self, todo: &Record) -> Record {
            let mut todo = todo.clone();
            if self.old {
                (todo.going, todo.position) = (None, None);
            }
            todo
        }
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        fn old() -> Self {
            let fake = Self::default();
            fake.state().old = true;
            fake
        }

        fn state(&self) -> MutexGuard<'_, State> {
            self.0.lock().unwrap()
        }

        fn enter(&self) -> Result<MutexGuard<'_, State>, ApiError> {
            let delay = self.state().delay;
            thread::sleep(delay);
            let state = self.state();
            state.error.clone().map_or(Ok(state), Err)
        }

        fn add(&self, title: &str, completed: bool, updated_at: &str) -> String {
            let mut state = self.state();
            state.next_id += 1;
            // Scrambled, so that ids do not happen to follow the order of creation.
            let scrambled = state.next_id.wrapping_mul(0x9E37_79B9_7F4A) & 0xFFFF_FFFF_FFFF;
            let id = format!("00000000-0000-4000-8000-{scrambled:012x}");
            let last = state.todos.iter().filter_map(|todo| todo.position).max();
            state.todos.push(Record {
                id: id.clone(),
                title: title.to_string(),
                completed,
                going: Some(false),
                position: Some(last.unwrap_or(0).max(0) + STEP),
                updated_at: updated_at.to_string(),
            });
            id
        }

        fn patch(&self, id: &str, edit: Edit) {
            let mut state = self.state();
            let todo = state.todos.iter_mut().find(|todo| todo.id == id).unwrap();
            todo.title = edit.title.unwrap_or(todo.title.clone());
            todo.completed = edit.completed.unwrap_or(todo.completed);
            todo.going = edit
                .going
                .or(todo.going)
                .map(|going| going && !todo.completed);
            todo.position = edit.position.or(todo.position);
            todo.updated_at = TODAY.to_string();
        }

        fn edit(&self, id: &str, title: Option<&str>, completed: Option<bool>) {
            self.patch(
                id,
                Edit {
                    title: title.map(str::to_string),
                    completed,
                    ..Edit::default()
                },
            );
        }

        /// What every client shows: a column sorted by position, then by id.
        fn column(&self, column: Column) -> Vec<String> {
            let mut todos = self.state().todos.clone();
            todos.retain(|todo| todo.column() == column);
            todos.sort_by_key(|todo| (todo.position, todo.id.clone()));
            todos.into_iter().map(|todo| todo.title).collect()
        }

        /// Logs a write, and catches fields that the server does not know.
        fn check(&self, action: &str, edit: &Edit) -> Result<(), ApiError> {
            let mut state = self.enter()?;
            let json = serde_json::to_string(edit).unwrap();
            state.writes.push(format!("{action} {json}"));
            let unknown = edit.going.is_some() || edit.position.is_some();
            assert!(!(state.old && unknown), "{json} sent to an old server");
            Ok(())
        }

        fn remove(&self, id: &str) {
            self.state().todos.retain(|todo| todo.id != id);
        }

        fn titles(&self) -> Vec<(String, bool)> {
            let mut titles: Vec<_> = (self.state().todos.iter())
                .map(|todo| (todo.title.clone(), todo.completed))
                .collect();
            titles.sort();
            titles
        }

        fn writes(&self) -> Vec<String> {
            std::mem::take(&mut self.state().writes)
        }
    }

    fn worker_title(title: &str) -> Result<String, ApiError> {
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty()
            || title.encode_utf16().count() > 160
            || title.chars().any(char::is_control)
        {
            return Err(ApiError::Status(400));
        }
        Ok(title)
    }

    impl Api for Fake {
        fn list(&self) -> Result<Vec<Record>, ApiError> {
            let state = self.enter()?;
            let visible = |todo: &&Record| state.hidden.as_ref() != Some(&todo.id);
            let visible = state.todos.iter().rev().filter(visible);
            Ok(visible.map(|todo| state.show(todo)).collect())
        }

        fn get(&self, id: &str) -> Result<Option<Record>, ApiError> {
            let state = self.enter()?;
            let todo = state.todos.iter().find(|todo| todo.id == id);
            Ok(todo.map(|todo| state.show(todo)))
        }

        fn create(&self, todo: &Edit) -> Result<Record, ApiError> {
            self.check("create", todo)?;
            assert_eq!(todo.completed, None);
            let title = worker_title(todo.title.as_ref().unwrap())?;
            let id = self.add(&title, false, TODAY);
            let (going, position) = (todo.going, todo.position);
            self.patch(
                &id,
                Edit {
                    going,
                    position,
                    ..Edit::default()
                },
            );
            Ok(self.get(&id)?.unwrap())
        }

        fn update(&self, id: &str, edit: &Edit) -> Result<Option<Record>, ApiError> {
            self.check("update", edit)?;
            assert_ne!(*edit, Edit::default());
            let title = edit.title.as_deref().map(worker_title).transpose()?;
            if self.get(id)?.is_none() {
                return Ok(None);
            }
            self.patch(id, Edit { title, ..*edit });
            self.get(id)
        }

        fn delete(&self, id: &str) -> Result<(), ApiError> {
            self.enter()?.writes.push("delete".to_string());
            self.remove(id);
            Ok(())
        }
    }

    // ── helpers ───────────────────────────────────────────────────────────────

    fn board(titles: &[(&str, Column)]) -> Board {
        let mut board = Board::default();
        board.bind_server(URL);
        for (title, column) in titles {
            add(&mut board, title, *column);
        }
        board
    }

    fn add(board: &mut Board, title: &str, column: Column) {
        board.tasks.push(Task {
            id: board.next_id,
            title: title.to_string(),
            column,
            ..Task::default()
        });
        board.next_id += 1;
    }

    fn shown(board: &Board) -> Vec<(&str, Column)> {
        let task = |task| -> (&str, Column) {
            let task: &Task = task;
            (&task.title, task.column)
        };
        board.tasks.iter().map(task).collect()
    }

    /// One round, with edits happening on the real board before its results arrive. Ranks the
    /// board where the app saves it.
    fn sync_during(
        fake: &Fake,
        board: &mut Board,
        edit: impl FnOnce(&mut Board),
    ) -> Result<(), ApiError> {
        let mut changes = Vec::new();
        board.rank();
        let result = round(fake, board.clone(), now(), &mut |change| {
            changes.push(change);
        });
        edit(board);
        board.rank();
        let trickle = fake.state().trickle;
        for change in changes {
            change.apply(board, now());
            if trickle {
                board.rank();
            }
        }
        board.rank();
        result
    }

    fn sync(fake: &Fake, board: &mut Board) {
        sync_during(fake, board, |_| {}).unwrap();
    }

    fn id(board: &Board, title: &str) -> String {
        let task = board.tasks.iter().find(|task| task.title == title).unwrap();
        task.link.clone().unwrap().id
    }

    fn column(board: &Board, column: Column) -> Vec<&str> {
        let tasks = board.tasks.iter().filter(|task| task.column == column);
        tasks.map(|task| task.title.as_str()).collect()
    }

    /// Drops a task into a column at a row, like carrying it there.
    fn carry(board: &mut Board, title: &str, to: Column, row: usize) {
        let from = board.tasks.iter().position(|task| task.title == title);
        let mut task = board.tasks.remove(from.unwrap());
        task.column = to;
        let peers = (board.tasks.iter().enumerate()).filter(|(_, task)| task.column == to);
        let at = peers.map(|(index, _)| index).nth(row);
        board.tasks.insert(at.unwrap_or(board.tasks.len()), task);
        board.rank();
    }

    /// Settled means that another round has nothing to say.
    fn assert_settled(fake: &Fake, board: &mut Board) {
        fake.writes();
        assert!(!has_unsent(board));
        round(fake, board.clone(), now(), &mut |change| {
            panic!("unexpected {change:?}")
        })
        .unwrap();
        assert!(fake.writes().is_empty());
    }

    // ── merging ───────────────────────────────────────────────────────────────

    #[test]
    fn first_sync_links_twins_and_exchanges_the_rest() {
        let fake = Fake::default();
        fake.add("[api] fix   login", false, TODAY);
        fake.add("from phone", false, TODAY);
        fake.add("done today", true, TODAY);
        fake.add("done long ago", true, LONG_AGO);
        fake.add("shipped", true, LONG_AGO);

        let mut board = board(&[
            ("[API] fix login", Column::Going),
            ("local", Column::Todo),
            ("shipped", Column::Done),
        ]);
        sync(&fake, &mut board);
        assert_eq!(
            shown(&board),
            [
                ("[API] fix login", Column::Going),
                ("local", Column::Todo),
                ("from phone", Column::Todo),
                ("shipped", Column::Done),
                ("done today", Column::Done),
            ]
        );
        assert_eq!(board.tasks[4].done_at, parse_utc(TODAY));
        // Old completed todos are left alone, even one with the title of a local task.
        assert_eq!(
            fake.writes(),
            [
                r#"create {"title":"local","position":0}"#,
                r#"create {"title":"shipped","position":-1048576}"#,
                r#"update {"completed":true}"#
            ]
        );
        assert_eq!(fake.titles().len(), 7);
        // The twin was already in GOING here.
        sync(&fake, &mut board);
        assert_eq!(fake.writes(), [r#"update {"going":true}"#]);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn old_servers_sync_titles_and_completion_only() {
        let fake = Fake::old();
        let mut board = board(&[("a", Column::Going), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        let id = board.tasks[0].link.clone().unwrap().id;
        assert_settled(&fake, &mut board);

        fake.edit(&id, Some("a2"), None);
        sync(&fake, &mut board);
        assert_eq!(shown(&board)[0], ("a2", Column::Going));

        fake.edit(&id, None, Some(true));
        sync(&fake, &mut board);
        assert_eq!(shown(&board)[0], ("a2", Column::Done));
        assert_eq!(board.tasks[0].done_at, parse_utc(TODAY));

        fake.edit(&id, None, Some(false));
        sync(&fake, &mut board);
        assert_eq!(shown(&board)[0], ("a2", Column::Todo));
        assert_eq!(board.tasks[0].done_at, None);
        assert_settled(&fake, &mut board);

        // Moving between TODO and GOING, or up and down, is nobody else's business.
        board.tasks[0].column = Column::Going;
        assert_settled(&fake, &mut board);
        add(&mut board, "c", Column::Todo);
        sync(&fake, &mut board);
        board.tasks.reverse();
        board.rank();
        assert_settled(&fake, &mut board);
        assert_eq!(column(&board, Column::Todo), ["c", "b"]);
        assert!(!serde_json::to_string(&board).unwrap().contains("position"));
    }

    #[test]
    fn edits_on_both_sides_merge_per_field() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo)]);
        sync(&fake, &mut board);
        let id = board.tasks[0].link.clone().unwrap().id;

        fake.edit(&id, Some("remote"), None);
        board.tasks[0].column = Column::Done;
        sync(&fake, &mut board);
        assert_eq!(shown(&board), [("remote", Column::Done)]);

        fake.edit(&id, Some("remote again"), None);
        board.tasks[0].title = "local".to_string();
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("local".to_string(), true)]);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn edits_made_during_a_round_survive_it() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo)]);

        // While it is being created, the task is renamed and finished.
        sync_during(&fake, &mut board, |board| {
            board.tasks[0].title = "b".to_string();
            board.tasks[0].column = Column::Done;
        })
        .unwrap();
        assert_eq!(shown(&board), [("b", Column::Done)]);
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("b".to_string(), true)]);

        // An edit is undone while it is being sent.
        board.tasks[0].title = "c".to_string();
        sync_during(&fake, &mut board, |board| {
            board.tasks[0].title = "b".to_string();
        })
        .unwrap();
        assert_eq!(fake.titles(), [("c".to_string(), true)]);
        assert!(has_unsent(&board));
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("b".to_string(), true)]);

        // A task is deleted while it is being created.
        add(&mut board, "oops", Column::Todo);
        let oops = board.tasks[1].id;
        sync_during(&fake, &mut board, |board| board.remove(oops)).unwrap();
        assert_eq!(fake.titles().len(), 2);
        sync(&fake, &mut board);
        assert_eq!(shown(&board), [("b", Column::Done)]);
        assert_eq!(fake.titles().len(), 1);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn a_lost_create_response_does_not_duplicate() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo)]);
        // The server got it, but kantui died before hearing back.
        round(&fake, board.clone(), now(), &mut |_| {}).unwrap();
        sync(&fake, &mut board);
        assert_eq!(fake.titles().len(), 1);
        assert_eq!(board.tasks.len(), 1);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn local_deletions_reach_the_server_once() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        fake.writes();
        let (a, b) = (board.tasks[0].clone(), board.tasks[1].clone());

        board.remove(a.id);
        board.remove(b.id);
        fake.remove(&b.link.unwrap().id);

        // While the server fails, the deleted task must not come back.
        fake.state().error = Some(ApiError::Status(500));
        assert!(sync_during(&fake, &mut board, |_| {}).is_err());
        fake.state().error = None;
        let json = serde_json::to_string(&board).unwrap();
        let mut board: Board = serde_json::from_str(&json).unwrap();
        Change::Found(fake.state().todos[0].clone()).apply(&mut board, now());
        assert!(board.tasks.is_empty());

        sync(&fake, &mut board);
        assert!(board.tasks.is_empty());
        assert!(fake.titles().is_empty());
        assert_eq!(fake.writes(), ["delete"]);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn remote_deletions_need_proof_and_spare_unsent_edits() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        let id = |board: &Board, index: usize| board.tasks[index].link.clone().unwrap().id;

        // Paging missed the todo, but it still exists.
        fake.state().hidden = Some(id(&board, 0));
        sync(&fake, &mut board);
        assert_eq!(board.tasks.len(), 2);
        assert_settled(&fake, &mut board);
        fake.state().hidden = None;

        // One is deleted remotely while edited here; the other one just goes.
        fake.remove(&id(&board, 0));
        fake.remove(&id(&board, 1));
        board.tasks[0].title = "a, edited".to_string();
        sync(&fake, &mut board);
        assert_eq!(shown(&board), [("a, edited", Column::Todo)]);
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("a, edited".to_string(), false)]);
        assert_settled(&fake, &mut board);

        // The edit happens after the round noticed the deletion.
        fake.remove(&id(&board, 0));
        sync_during(&fake, &mut board, |board| {
            board.tasks[0].column = Column::Done;
        })
        .unwrap();
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("a, edited".to_string(), true)]);
    }

    #[test]
    fn cleanup_deletes_the_synced_copy_unless_it_was_reopened() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Done), ("b", Column::Done)]);
        board.stamp_done(now());
        sync(&fake, &mut board);
        let reopened = board.tasks[1].link.clone().unwrap().id;
        fake.edit(&reopened, None, Some(false));

        assert_eq!(board.take_expired(now() + DONE_TTL_SECS).len(), 2);
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("b".to_string(), false)]);
        assert_eq!(shown(&board), [("b", Column::Todo)]);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn another_server_starts_from_scratch() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Going), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        board.remove(2);
        assert_eq!(board.tombstones().len(), 1);

        board.bind_server(URL);
        assert!(board.tasks[0].link.is_some());

        let other = Fake::default();
        other.add("b", false, TODAY);
        board.bind_server("https://other.example.workers.dev");
        assert!(board.tombstones().is_empty());
        assert_eq!(board.tasks[0].position, None);
        sync(&other, &mut board);
        assert_eq!(shown(&board), [("a", Column::Going), ("b", Column::Todo)]);
        assert_eq!(
            other.writes(),
            [r#"create {"title":"a","going":true,"position":2097152}"#]
        );
        assert_eq!(fake.titles().len(), 2);
    }

    #[test]
    fn titles_converge_without_ping_pong() {
        let fake = Fake::default();
        for title in ["[api]", "[api]x", "[ a  b ]  c", "[ß] straße"] {
            fake.add(title, false, TODAY);
        }
        fake.add("\u{1b}[31mred\u{7}\u{85}alert", false, TODAY);
        let mut board = board(&[("  [web]   a \u{feff} b ", Column::Todo)]);
        sync(&fake, &mut board);
        assert_settled(&fake, &mut board);
        for task in &board.tasks {
            assert!(!task.title.chars().any(char::is_control));
            assert_eq!(
                canonical_title(&task.title),
                canonical_title(&canonical_title(&task.title))
            );
        }
        let titles: Vec<_> = board.tasks.iter().map(|task| task.title.as_str()).collect();
        assert_eq!(
            titles[1..],
            [
                "[api]",
                "[API] x",
                "[A B] c",
                "[SS] straße",
                "[31mred alert"
            ]
        );
        assert!(fake.titles().contains(&("[WEB] a b".to_string(), false)));
    }

    #[test]
    fn long_titles_stay_local_and_whole() {
        let fake = Fake::default();
        // 81 emoji are 162 UTF-16 code units.
        let long = "😀".repeat(81);
        let mut board = board(&[(&long, Column::Todo), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        assert_eq!(fake.titles(), [("b".to_string(), false)]);
        assert_settled(&fake, &mut board);

        // A linked task that outgrows the limit still syncs its column.
        let id = board.tasks[1].link.clone().unwrap().id;
        board.tasks[1].title = long.clone();
        board.tasks[1].column = Column::Done;
        fake.edit(&id, Some("b2"), None);
        sync(&fake, &mut board);
        assert_eq!(shown(&board)[1], (long.as_str(), Column::Done));
        assert_eq!(fake.titles(), [("b2".to_string(), true)]);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn one_rejected_task_does_not_block_the_others() {
        struct Picky(Fake);
        impl Api for Picky {
            fn list(&self) -> Result<Vec<Record>, ApiError> {
                self.0.list()
            }
            fn get(&self, id: &str) -> Result<Option<Record>, ApiError> {
                self.0.get(id)
            }
            fn create(&self, todo: &Edit) -> Result<Record, ApiError> {
                match todo.title.as_deref() {
                    Some("bad") => Err(ApiError::Status(400)),
                    _ => self.0.create(todo),
                }
            }
            fn update(&self, id: &str, edit: &Edit) -> Result<Option<Record>, ApiError> {
                self.0.update(id, edit)
            }
            fn delete(&self, id: &str) -> Result<(), ApiError> {
                self.0.delete(id)
            }
        }
        let fake = Fake::default();
        let board = board(&[("bad", Column::Todo), ("good", Column::Todo)]);
        let result = round(&Picky(fake.clone()), board, now(), &mut |_| {});
        assert_eq!(result, Err(ApiError::Status(400)));
        assert_eq!(fake.titles(), [("good".to_string(), false)]);
    }

    #[test]
    fn going_syncs_both_ways() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Going), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        assert_settled(&fake, &mut board);
        assert_eq!(fake.column(Column::Going), ["a"]);

        carry(&mut board, "b", Column::Going, 1);
        assert!(has_unsent(&board));
        sync(&fake, &mut board);
        assert_eq!(fake.writes(), [r#"update {"going":true}"#]);
        assert_settled(&fake, &mut board);

        let set = |id: &str, completed, going| {
            let edit = Edit {
                completed: Some(completed),
                going: Some(going),
                ..Edit::default()
            };
            fake.patch(id, edit);
        };
        let (a, b) = (id(&board, "a"), id(&board, "b"));
        set(&a, false, false);
        set(&b, true, true);
        sync(&fake, &mut board);
        assert_eq!(shown(&board), [("a", Column::Todo), ("b", Column::Done)]);
        assert_eq!(board.tasks[1].done_at, parse_utc(TODAY));

        // Reopened straight into GOING.
        set(&b, false, true);
        sync(&fake, &mut board);
        assert_eq!(column(&board, Column::Going), ["b"]);
        assert_eq!(board.tasks[1].done_at, None);
        assert_settled(&fake, &mut board);
    }

    /// Where a task ends up when both sides move it between two rounds.
    #[test]
    fn column_conflicts() {
        use Column::{Done, Going, Todo};
        for (before, here, there, after) in [
            (Todo, Going, Done, Done),
            (Going, Todo, Done, Done),
            (Going, Going, Done, Done),
            (Going, Done, Todo, Done),
            (Todo, Done, Going, Done),
            (Done, Going, Done, Going),
            (Done, Todo, Going, Going),
            (Done, Done, Todo, Todo),
            (Done, Done, Going, Going),
            (Done, Going, Todo, Going),
            (Going, Todo, Going, Todo),
            (Todo, Todo, Going, Going),
        ] {
            let there = Edit {
                completed: Some(there == Done),
                going: Some(there == Going),
                ..Edit::default()
            };
            let case = format!("{before:?}: {here:?} here, {there:?} there");
            let fake = Fake::default();
            let mut board = board(&[("a", before)]);
            sync(&fake, &mut board);
            assert_settled(&fake, &mut board);
            fake.patch(&id(&board, "a"), there);
            carry(&mut board, "a", here, 0);
            sync(&fake, &mut board);
            assert_eq!(shown(&board), [("a", after)], "{case}");
            assert_eq!(fake.column(after), ["a"], "{case}");
            assert_settled(&fake, &mut board);
        }
    }

    #[test]
    fn column_moves_during_a_round_survive_it() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Going)]);
        sync(&fake, &mut board);
        fake.writes();

        // There and back between two rounds is no change.
        carry(&mut board, "a", Column::Done, 0);
        carry(&mut board, "a", Column::Going, 0);
        assert_settled(&fake, &mut board);

        // There while a round starts, and back while it runs.
        carry(&mut board, "a", Column::Done, 0);
        let back = |board: &mut Board| carry(board, "a", Column::Going, 0);
        sync_during(&fake, &mut board, back).unwrap();
        assert_eq!(fake.column(Column::Done), ["a"]);
        assert_eq!(shown(&board), [("a", Column::Going)]);
        sync(&fake, &mut board);
        assert_eq!(
            fake.writes(),
            [
                r#"update {"completed":true}"#,
                r#"update {"completed":false,"going":true}"#
            ]
        );
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn one_move_is_one_request() {
        let fake = Fake::default();
        let titles = ["a", "b", "c", "d", "e"].map(|title| (title, Column::Todo));
        let mut board = board(&titles);
        sync(&fake, &mut board);
        assert_settled(&fake, &mut board);
        assert_eq!(fake.column(Column::Todo), ["a", "b", "c", "d", "e"]);

        for (title, to, row) in [
            ("e", Column::Todo, 0),
            ("a", Column::Todo, 4),
            ("c", Column::Todo, 1),
            ("b", Column::Going, 0),
            ("d", Column::Going, 0),
            ("a", Column::Going, 1),
            ("d", Column::Done, 0),
            ("a", Column::Done, 0),
            ("a", Column::Todo, 1),
        ] {
            carry(&mut board, title, to, row);
            sync(&fake, &mut board);
            assert_eq!(fake.writes().len(), 1, "{title} to {to:?} {row}");
            assert_eq!(fake.column(to), column(&board, to));
            assert_eq!(fake.column(to)[row.min(fake.column(to).len() - 1)], title);
            assert_settled(&fake, &mut board);
        }

        // Always into the same gap, until it is used up and the column is numbered anew.
        let mut busiest = 0;
        for turn in 0..30 {
            let last = column(&board, Column::Todo).pop().unwrap().to_string();
            carry(&mut board, &last, Column::Todo, 1);
            sync(&fake, &mut board);
            let writes = fake.writes().len();
            assert!(writes == 1 || turn > 10, "{writes} writes in turn {turn}");
            busiest = busiest.max(writes);
            assert_eq!(fake.column(Column::Todo), column(&board, Column::Todo));
            assert_settled(&fake, &mut board);
        }
        assert_eq!(busiest, column(&board, Column::Todo).len());
    }

    #[test]
    fn remote_order_arrives_and_ties_go_by_id() {
        let fake = Fake::default();
        let mut board = board(&[
            ("a", Column::Todo),
            ("b", Column::Todo),
            ("c", Column::Todo),
        ]);
        sync(&fake, &mut board);
        let ids = ["a", "b", "c"].map(|title| id(&board, title));
        let set = |index: usize, position| {
            let edit = Edit {
                position: Some(position),
                ..Edit::default()
            };
            fake.patch(&ids[index], edit);
        };
        set(2, -5);
        sync(&fake, &mut board);
        assert_eq!(column(&board, Column::Todo), ["c", "a", "b"]);
        assert_settled(&fake, &mut board);

        (0..3).for_each(|index| set(index, 7));
        sync(&fake, &mut board);
        assert_eq!(fake.column(Column::Todo), column(&board, Column::Todo));
        assert_settled(&fake, &mut board);

        // A tie has no room for a third, so the new order gets new numbers.
        board.tasks.rotate_left(1);
        let order: Vec<_> = (board.tasks.iter().map(|task| task.title.clone())).collect();
        board.rank();
        sync(&fake, &mut board);
        assert_eq!(fake.column(Column::Todo), order);
        assert_settled(&fake, &mut board);

        // Moved on both sides: the unsent move wins, the other task follows.
        let last = column(&board, Column::Todo)[2].to_string();
        carry(&mut board, &last, Column::Todo, 0);
        let index = |title: &str| ["a", "b", "c"].iter().position(|t| *t == title).unwrap();
        set(index(&last), STEP * 50);
        set(index(&order[0]), STEP * 40);
        sync(&fake, &mut board);
        let expected = [&order[2], &order[1], &order[0]];
        assert_eq!(column(&board, Column::Todo), expected);
        assert_eq!(fake.column(Column::Todo), column(&board, Column::Todo));
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn a_linked_board_meets_the_upgraded_server() {
        // Written before `going` and `position` existed.
        let fake = Fake::old();
        let ids = ["a", "b", "c", "d"].map(|title| fake.add(title, false, TODAY));
        let task = |index: usize, title: &str, column: &str| {
            let link = &ids[index];
            format!(
                r#"{{"id":{},"title":"{title}","column":"{column}","link":{{"id":"{link}","title":"{title}","completed":false}}}}"#,
                index + 1
            )
        };
        let json = format!(
            r#"{{"tasks":[{},{},{},{}],"next_id":5,"project_colors":{{}},"sync":{{"server":"{URL}"}}}}"#,
            task(2, "c", "todo"),
            task(3, "d", "going"),
            task(0, "a", "todo"),
            task(1, "b", "todo"),
        );
        let mut board: Board = serde_json::from_str(&json).unwrap();
        board.bind_server(URL);
        assert_settled(&fake, &mut board);
        assert_eq!(serde_json::to_string(&board).unwrap(), json);

        // Someone adds and starts tasks before this board gets to see the new server.
        fake.state().old = false;
        fake.add("phone", false, TODAY);
        let going = Some(true);
        fake.patch(
            &ids[1],
            Edit {
                going,
                ..Edit::default()
            },
        );
        assert!(!has_unsent(&board));
        sync(&fake, &mut board);
        assert_eq!(fake.writes(), [r#"update {"going":true}"#]);
        assert_eq!(column(&board, Column::Todo), ["c", "a", "phone"]);
        let mut started = column(&board, Column::Going);
        started.sort();
        assert_eq!(started, ["b", "d"]);

        // The order here wins, at the price of one position.
        sync(&fake, &mut board);
        assert_eq!(fake.writes().len(), 1);
        for each in Column::ALL {
            assert_eq!(fake.column(each), column(&board, each));
        }
        assert_settled(&fake, &mut board);

        // And back: the old server is left alone again.
        fake.state().old = true;
        sync(&fake, &mut board);
        carry(&mut board, "c", Column::Going, 0);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn twins_started_on_either_side_are_going() {
        let fake = Fake::default();
        let ids = ["a", "b", "x"].map(|title| fake.add(title, false, TODAY));
        for id in &ids[1..] {
            let going = Some(true);
            fake.patch(
                id,
                Edit {
                    going,
                    ..Edit::default()
                },
            );
        }
        let mut board = board(&[
            ("x", Column::Todo),
            ("b", Column::Todo),
            ("x", Column::Going),
            ("a", Column::Going),
        ]);
        sync(&fake, &mut board);
        sync(&fake, &mut board);
        assert_eq!(column(&board, Column::Todo), ["x"]);
        assert_eq!(column(&board, Column::Going).len(), 3);
        assert_eq!(fake.titles().len(), 4);
        for each in Column::ALL {
            assert_eq!(fake.column(each), column(&board, each));
        }
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn a_lost_create_response_keeps_column_and_order() {
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo), ("b", Column::Going)]);
        sync(&fake, &mut board);
        add(&mut board, "c", Column::Going);
        carry(&mut board, "c", Column::Going, 0);
        round(&fake, board.clone(), now(), &mut |_| {}).unwrap();
        assert_eq!(fake.column(Column::Going), ["c", "b"]);
        sync(&fake, &mut board);
        assert_eq!(column(&board, Column::Going), ["c", "b"]);
        assert_eq!(fake.titles().len(), 3);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn deletions_beat_a_new_order_but_not_a_new_column() {
        let fake = Fake::default();
        let titles = ["a", "b", "c"].map(|title| (title, Column::Todo));
        let mut board = board(&titles);
        sync(&fake, &mut board);
        fake.remove(&id(&board, "b"));
        fake.remove(&id(&board, "c"));
        carry(&mut board, "c", Column::Todo, 0);
        carry(&mut board, "b", Column::Going, 0);
        sync(&fake, &mut board);
        sync(&fake, &mut board);
        assert_eq!(shown(&board), [("a", Column::Todo), ("b", Column::Going)]);
        assert_eq!(fake.column(Column::Going), ["b"]);
        assert_settled(&fake, &mut board);

        // Cleaned up here, but reopened into GOING elsewhere.
        carry(&mut board, "a", Column::Done, 0);
        sync(&fake, &mut board);
        let reopened = Edit {
            completed: Some(false),
            going: Some(true),
            ..Edit::default()
        };
        fake.patch(&id(&board, "a"), reopened);
        board.remove(1);
        sync(&fake, &mut board);
        assert_eq!(column(&board, Column::Going), fake.column(Column::Going));
        assert_eq!(column(&board, Column::Going).len(), 2);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn a_server_that_keeps_its_own_values_is_not_asked_twice() {
        /// Accepts every edit, but ignores the new fields.
        struct Stubborn(Fake);
        impl Api for Stubborn {
            fn list(&self) -> Result<Vec<Record>, ApiError> {
                self.0.list()
            }
            fn get(&self, id: &str) -> Result<Option<Record>, ApiError> {
                self.0.get(id)
            }
            fn create(&self, todo: &Edit) -> Result<Record, ApiError> {
                self.0.create(todo)
            }
            fn update(&self, id: &str, edit: &Edit) -> Result<Option<Record>, ApiError> {
                self.0.check("update", edit)?;
                self.0.get(id)
            }
            fn delete(&self, id: &str) -> Result<(), ApiError> {
                self.0.delete(id)
            }
        }
        let fake = Fake::default();
        let mut board = board(&[("a", Column::Todo), ("b", Column::Todo)]);
        sync(&fake, &mut board);
        fake.writes();
        carry(&mut board, "b", Column::Todo, 0);
        carry(&mut board, "a", Column::Going, 0);
        let copy = board.clone();
        round(&Stubborn(fake.clone()), copy, now(), &mut |change| {
            change.apply(&mut board, now());
        })
        .unwrap();
        board.rank();
        assert!(!fake.writes().is_empty());
        assert_eq!(column(&board, Column::Todo), ["a", "b"]);
        assert_settled(&fake, &mut board);
    }

    #[test]
    fn two_boards_editing_at_random_converge() {
        fn edit(board: &mut Board, dice: &mut impl FnMut(usize) -> usize) {
            let count = board.tasks.len();
            match dice(8) {
                0 | 1 => add(board, ["x", "[p] y", "z"][dice(3)], Column::ALL[dice(3)]),
                _ if count == 0 => {}
                2 => board.remove(board.tasks[dice(count)].id),
                3 => board.tasks[dice(count)].column = Column::ALL[dice(3)],
                4..=6 => {
                    let title = board.tasks[dice(count)].title.clone();
                    carry(board, &title, Column::ALL[dice(3)], dice(count));
                }
                _ => board.tasks[dice(count)].title = format!("t{}", dice(4)),
            }
        }
        for seed in 1..=300u64 {
            let mut state = seed;
            let mut dice = |sides: usize| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                (state >> 33) as usize % sides
            };
            // Some servers are old, and some of those get upgraded halfway.
            let fake = Fake::default();
            fake.state().old = seed % 4 > 1;
            fake.state().trickle = seed % 8 > 3;
            let mut boards = [board(&[]), board(&[])];
            for step in 0..30 {
                if step == 15 && seed % 4 == 2 {
                    fake.state().old = false;
                }
                // The other app, which likes to put tasks in the same place.
                let todos = fake.state().todos.len();
                if todos > 0 && !fake.state().old && dice(3) == 0 {
                    let id = fake.state().todos[dice(todos)].id.clone();
                    let edit = Edit {
                        completed: (dice(3) == 0).then_some(dice(2) == 0),
                        going: (dice(2) == 0).then_some(dice(2) == 0),
                        position: (dice(2) == 0).then_some(STEP + dice(3) as i64),
                        title: None,
                    };
                    fake.patch(&id, edit);
                }
                let board = &mut boards[dice(2)];
                edit(board, &mut dice);
                match dice(3) {
                    0 => sync(&fake, board),
                    1 => sync_during(&fake, board, |board| edit(board, &mut dice)).unwrap(),
                    _ => {}
                }
            }
            for _ in 0..4 {
                boards.iter_mut().for_each(|board| sync(&fake, board));
            }
            for board in &mut boards {
                let mut titles: Vec<_> = (board.tasks.iter())
                    .map(|task| (canonical_title(&task.title), is_done(task)))
                    .collect();
                titles.sort();
                assert_eq!(titles, fake.titles(), "seed {seed}");
                if !fake.state().old {
                    for each in Column::ALL {
                        let titles: Vec<_> = (fake.column(each).iter())
                            .map(|title| canonical_title(title))
                            .collect();
                        let shown: Vec<_> = (column(board, each).into_iter())
                            .map(canonical_title)
                            .collect();
                        assert_eq!(shown, titles, "seed {seed}");
                    }
                }
                assert_settled(&fake, board);
            }
        }
    }

    #[test]
    fn worker_timestamps_parse() {
        assert_eq!(parse_utc("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_utc("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(parse_utc("2026-01-10T00:00:00.123Z"), Some(1_768_003_200));
        for bad in [
            "",
            "2026-01-10",
            "2026-13-10T00:00:00.000Z",
            "2026-01-10T00:00:00.000+07:00",
            "2026-01-10T+1:00:00.000Z",
            "yesterday, I believe",
        ] {
            assert_eq!(parse_utc(bad), None, "{bad}");
        }
    }

    // ── the board on screen ───────────────────────────────────────────────────

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "kantui-sync-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        env::temp_dir().join(name)
    }

    fn app(fake: &Fake, board: Board) -> (App, PathBuf) {
        let path = temp_dir().join("board.json");
        let mut app = App::new(board, path.clone());
        app.sync = Some(Syncer::start(fake.clone()).unwrap());
        (app, path)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Runs frames until `done`, skipping the debounce.
    fn run_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let give_up = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < give_up, "sync got stuck");
            app.sync_tick();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn sync_app(app: &mut App) {
        app.sync.as_mut().unwrap().next_at = Instant::now();
        app.sync_tick();
        run_until(app, |app| !app.sync.as_ref().unwrap().busy);
        app.sync_tick();
    }

    #[test]
    fn remote_changes_keep_the_selected_task_selected() {
        let fake = Fake::default();
        let (mut app, _) = app(
            &fake,
            board(&[
                ("a", Column::Todo),
                ("b", Column::Todo),
                ("c", Column::Todo),
            ]),
        );
        sync_app(&mut app);
        press(&mut app, KeyCode::Down);
        let link = |app: &App, index: usize| app.board.tasks[index].link.clone().unwrap().id;

        fake.remove(&link(&app, 0));
        sync_app(&mut app);
        assert_eq!(app.selected_task().unwrap().title, "b");
        assert_eq!(app.rows[0], 0);

        fake.edit(&link(&app, 0), None, Some(true));
        sync_app(&mut app);
        assert_eq!(app.column, 2);
        assert_eq!(app.selected_task().unwrap().title, "b");
    }

    #[test]
    fn carrying_holds_back_changes_but_not_new_ids() {
        let fake = Fake::default();
        let (mut app, path) = app(&fake, board(&[("a", Column::Todo), ("b", Column::Todo)]));
        fake.add("phone", false, TODAY);
        fake.state().delay = Duration::from_millis(5);

        app.sync_tick();
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Right);
        run_until(&mut app, |app| !app.sync.as_ref().unwrap().busy);
        assert_eq!(app.board.tasks.len(), 2);
        assert!(app.board.tasks.iter().all(|task| task.link.is_some()));
        // The ids are already on disk, the undecided move is not.
        let saved = Board::load(&path).unwrap();
        assert!(saved.tasks.iter().all(|task| task.link.is_some()));
        assert_eq!(saved.tasks[0].column, Column::Todo);

        press(&mut app, KeyCode::Esc);
        app.sync_tick();
        assert_eq!(app.board.tasks.len(), 3);
        assert_eq!(app.board.tasks[0].title, "a");
        assert_eq!(app.board.tasks[0].column, Column::Todo);
        assert!(!has_unsent(&app.board));
        assert_eq!(fake.titles().len(), 3);
        assert_eq!(Board::load(&path).unwrap().tasks.len(), 3);
    }

    #[test]
    fn a_new_order_keeps_the_selection_and_waits_for_the_drop() {
        let fake = Fake::default();
        let titles = ["a", "b", "c"].map(|title| (title, Column::Todo));
        let (mut app, path) = app(&fake, board(&titles));
        sync_app(&mut app);
        sync_app(&mut app);
        fake.writes();
        let [b, c] = ["b", "c"].map(|title| id(&app.board, title));
        let set = |id: &str, position| {
            let edit = Edit {
                position: Some(position),
                ..Edit::default()
            };
            fake.patch(id, edit);
        };
        set(&c, -1);
        sync_app(&mut app);
        assert_eq!(column(&app.board, Column::Todo), ["c", "a", "b"]);
        assert_eq!(app.selected_task().unwrap().title, "a");
        assert_eq!(app.rows[0], 1);

        // Nothing moves while "a" is carried around, and dropping it is one request.
        set(&b, -2);
        fake.state().delay = Duration::from_millis(5);
        app.sync.as_mut().unwrap().next_at = Instant::now();
        app.sync_tick();
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Up);
        run_until(&mut app, |app| !app.sync.as_ref().unwrap().busy);
        assert_eq!(column(&app.board, Column::Todo), ["a", "c", "b"]);
        press(&mut app, KeyCode::Enter);
        app.sync_tick();
        sync_app(&mut app);
        assert_eq!(app.selected_task().unwrap().title, "a");
        assert_eq!(fake.writes().len(), 1);
        assert!(!has_unsent(&app.board));
        let saved = Board::load(&path).unwrap();
        for board in [&app.board, &saved] {
            assert_eq!(column(board, Column::Todo), fake.column(Column::Todo));
        }

        // The order in the file counts, even if its positions disagree after a crash.
        app.board.tasks.swap(0, 1);
        app.board.save(&path).unwrap();
        assert!(has_unsent(&Board::load(&path).unwrap()));
    }

    #[test]
    fn local_edits_go_out_soon_but_not_while_failing() {
        let fake = Fake::default();
        let (mut app, _) = app(&fake, board(&[("a", Column::Todo)]));
        sync_app(&mut app);
        let wait = |app: &App| {
            let sync = app.sync.as_ref().unwrap();
            sync.next_at.saturating_duration_since(Instant::now())
        };
        assert!(wait(&app) > DEBOUNCE * 2);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Enter);
        assert!(wait(&app) <= DEBOUNCE);

        fake.state().error = Some(ApiError::Status(403));
        sync_app(&mut app);
        assert_eq!(
            app.notice.as_deref(),
            Some("sync: this key can only read, use the write key")
        );
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Enter);
        assert!(wait(&app) > DEBOUNCE * 2);

        fake.state().error = None;
        sync_app(&mut app);
        assert_eq!(app.notice.as_deref(), Some("sync works again"));
        assert_eq!(fake.titles(), [("x".to_string(), false)]);
    }

    #[test]
    fn quitting_sends_what_is_left_within_the_limit() {
        let fake = Fake::default();
        let (mut quick, path) = app(&fake, board(&[("a", Column::Done)]));
        quick.mode = Mode::ConfirmDelete(1);
        assert!(quick.finish_sync(Duration::from_secs(5)));
        assert_eq!(fake.titles(), [("a".to_string(), true)]);
        assert!(!has_unsent(&Board::load(&path).unwrap()));

        fake.state().error = Some(ApiError::Unreachable("offline"));
        let (mut offline, _) = app(&fake, board(&[("b", Column::Todo)]));
        assert!(!offline.finish_sync(Duration::from_secs(5)));

        fake.state().error = None;
        fake.state().delay = Duration::from_secs(2);
        let (mut slow, _) = app(&fake, board(&[("b", Column::Todo)]));
        let start = Instant::now();
        assert!(!slow.finish_sync(Duration::from_millis(100)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    // ── configuration ─────────────────────────────────────────────────────────

    #[test]
    fn only_plain_https_urls_are_accepted() {
        assert_eq!(
            normalize_url(" HTTPS://Todo.Example.workers.dev:443/ ").unwrap(),
            URL
        );
        assert_eq!(
            normalize_url(&format!("{URL}/base/")).unwrap(),
            format!("{URL}/base")
        );
        for bad in [
            "",
            "todo.example.workers.dev",
            "http://todo.example.workers.dev",
            "http://localhost:8787",
            "https://",
            "https://me:secret@todo.example.workers.dev",
            "https://todo.example.workers.dev/?a=1",
            "https://todo.example.workers.dev/#x",
            "https://todo.example.workers.dev/a b",
            "https://todo.example.workers.dev/\r\nX: y",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_config_file_is_private_and_errors_keep_the_key_out() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_dir().join("sync.json");
        assert!(Config::read(&path).unwrap().is_none());
        for _ in 0..2 {
            Config::new(URL, KEY).unwrap().write(&path).unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let config = Config::read(&path).unwrap().unwrap();
        assert_eq!((config.url.as_str(), config.key.as_str()), (URL, KEY));

        for contents in [
            format!(r#"{{"url":"{URL}","key":"{KEY} {KEY}"}}"#),
            format!(r#"{{"url":"{URL}","{KEY}""#),
        ] {
            fs::write(&path, contents).unwrap();
            let error = Config::read(&path).err().unwrap();
            assert!(!format!("{error:?}").contains(KEY));
        }
    }

    // ── HTTP ──────────────────────────────────────────────────────────────────

    /// Serves `respond(request line, headers, body)` on a loopback port.
    fn serve(
        respond: impl Fn(&str, &str, &str) -> (u16, String) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream: TcpStream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") && headers != "\r\n" {
                    if reader.read_line(&mut headers).unwrap() == 0 {
                        break;
                    }
                }
                let headers = headers.to_lowercase();
                let length = (headers.lines())
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse().unwrap());
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let line = first.trim_end_matches(" HTTP/1.1\r\n").to_string();
                log.lock()
                    .unwrap()
                    .push(format!("{line} {body}").trim().to_string());

                let (status, answer) = respond(&line, &headers, &body);
                let extra = match status {
                    302 => format!("Location: {answer}\r\n"),
                    _ => String::new(),
                };
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    if status == 204 { 0 } else { answer.len() },
                    answer
                );
            }
        });
        (url, requests)
    }

    fn http(url: &str) -> HttpApi {
        HttpApi::new(Config {
            url: url.to_string(),
            key: KEY.to_string(),
        })
    }

    #[test]
    fn talks_to_the_worker_over_http() {
        let id = |n: usize| format!("00000000-0000-4000-8000-{n:012}");
        let record = move |n: usize, title: &str| {
            format!(
                r#"{{"id":"{}","title":"{title}","completed":false,"created_at":"{TODAY}","updated_at":"{TODAY}"}}"#,
                id(n)
            )
        };
        let (url, requests) = serve(move |line, headers, _| {
            if !headers.contains(&format!("authorization: bearer {KEY}\r\n")) {
                return (401, "{}".to_string());
            }
            let json = headers.contains("content-type: application/json\r\n");
            let missing = r#"{"error":"Task not found"}"#.to_string();
            match line {
                "GET /api/todos?limit=100&offset=0" => (
                    200,
                    format!(
                        r#"{{"todos":[{},{}],"next_offset":100}}"#,
                        record(1, "a"),
                        record(2, "b")
                    ),
                ),
                // The second page repeats a todo.
                "GET /api/todos?limit=100&offset=100" => (
                    200,
                    format!(
                        r#"{{"todos":[{},{}],"next_offset":null}}"#,
                        record(2, "b2"),
                        record(3, "c")
                    ),
                ),
                "POST /api/todos" if json => (201, record(4, "new")),
                _ if line.ends_with("000000000009") => (404, missing),
                // Not the Worker's own 404.
                _ if line.ends_with("000000000008") => (404, "<html>".to_string()),
                _ if line.starts_with("PATCH") && json => (200, record(1, "a2")),
                _ if line.starts_with("DELETE") => (204, String::new()),
                _ => (500, String::new()),
            }
        });
        let api = http(&url);

        let listed: Vec<_> = (api.list().unwrap().into_iter())
            .map(|record| record.title)
            .collect();
        assert_eq!(listed, ["a", "b2", "c"]);
        requests.lock().unwrap().clear();

        let new = Edit {
            title: Some("say \"hi\"".to_string()),
            ..Edit::default()
        };
        assert_eq!(api.create(&new).unwrap().id, id(4));
        let rename = Edit {
            title: Some("a2".to_string()),
            ..Edit::default()
        };
        let updated = api.update(&id(1), &rename).unwrap().unwrap();
        assert_eq!(updated.title, "a2");
        assert_eq!((updated.going, updated.position), (None, None));
        let rest = Edit {
            completed: Some(true),
            going: Some(false),
            position: Some(-5),
            title: None,
        };
        assert_eq!(api.update(&id(9), &rest), Ok(None));
        assert_eq!(api.get(&id(9)), Ok(None));
        assert_eq!(api.get(&id(8)), Err(ApiError::Status(404)));
        assert_eq!(api.delete(&id(1)), Ok(()));
        assert_eq!(api.delete(&id(9)), Ok(()));
        assert_eq!(api.delete(&id(8)), Err(ApiError::Status(404)));
        assert_eq!(api.get("../secrets"), Err(ApiError::Invalid));
        assert_eq!(
            requests.lock().unwrap()[..3],
            [
                r#"POST /api/todos {"title":"say \"hi\""}"#.to_string(),
                format!(r#"PATCH /api/todos/{} {{"title":"a2"}}"#, id(1)),
                format!(
                    r#"PATCH /api/todos/{} {{"completed":true,"going":false,"position":-5}}"#,
                    id(9)
                ),
            ]
        );
    }

    #[test]
    fn hostile_answers_are_errors() {
        let (elsewhere, leaked) = serve(|_, _, _| (200, String::new()));
        let (url, _) = serve(move |_, _, _| (302, elsewhere.clone()));
        assert_eq!(http(&url).list(), Err(ApiError::Status(302)));
        assert!(leaked.lock().unwrap().is_empty());

        let (url, _) = serve(|_, _, _| (200, "x".repeat(MAX_RESPONSE_BYTES as usize + 1)));
        assert_eq!(http(&url).list(), Err(ApiError::Invalid));

        // Paging that never moves on.
        let (url, _) = serve(|_, _, _| (200, r#"{"todos":[],"next_offset":0}"#.to_string()));
        assert_eq!(http(&url).list(), Err(ApiError::Invalid));

        let bad_id = r#"{"todos":[{"id":"../x","title":"a","completed":false,"updated_at":""}],"next_offset":null}"#;
        let (url, _) = serve(|_, _, _| (200, bad_id.to_string()));
        assert_eq!(http(&url).list(), Err(ApiError::Invalid));

        let error = http("http://127.0.0.1:1").list().unwrap_err();
        assert!(matches!(error, ApiError::Unreachable(_)));
        assert!(!format!("{error} {error:?}").contains(KEY));
    }
}
