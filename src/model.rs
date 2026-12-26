use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Column {
    Todo,
    Going,
    Done,
}

impl Column {
    pub const ALL: [Column; 3] = [Column::Todo, Column::Going, Column::Done];

    pub fn title(self) -> &'static str {
        match self {
            Column::Todo => "TODO",
            Column::Going => "GOING",
            Column::Done => "DONE",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Column::Todo => 0,
            Column::Going => 1,
            Column::Done => 2,
        }
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index.min(2)]
    }

    /// The column of a synced todo. Completed ones are never under way.
    pub fn of(completed: bool, going: bool) -> Self {
        match (completed, going) {
            (true, _) => Column::Done,
            (false, true) => Column::Going,
            (false, false) => Column::Todo,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: u64,
    pub title: String,
    pub column: Column,
    /// Unix seconds when the task landed in DONE; `None` anywhere else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done_at: Option<u64>,
    /// Where the task stands among the others on the sync server, lowest on top. Derived from
    /// the order of the board by [`Board::rank`]; `None` unless the server keeps an order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    /// The synced copy of this task, if it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<Link>,
}

/// A task as the sync server last reported it. Differences from the task are unsent edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub title: String,
    pub completed: bool,
    /// `None` here and below: the server did not know this field yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub going: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
}

/// Sync bookkeeping. Links and tombstones only mean something to the server they came from.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncState {
    pub server: String,
    /// Tasks deleted here whose synced copy still has to go.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tombstones: Vec<Tombstone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub id: String,
    /// Whether the synced copy was completed when the task was deleted.
    pub completed: bool,
}

impl Default for Task {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            column: Column::Todo,
            done_at: None,
            position: None,
            link: None,
        }
    }
}

impl Task {
    /// Whether the server still has to hear about a new column.
    pub fn is_moved(&self) -> bool {
        self.link.as_ref().is_some_and(|link| {
            link.completed != (self.column == Column::Done)
                || (link.going).is_some_and(|going| going != (self.column == Column::Going))
        })
    }

    /// Whether the server still has to hear about a new place in the column.
    pub fn is_reordered(&self) -> bool {
        let synced = self.link.as_ref().and_then(|link| link.position);
        synced.is_some() && self.position.is_some() && self.position != synced
    }
}

/// Finished tasks are cleaned up after a day in DONE.
pub const DONE_TTL_SECS: u64 = 24 * 60 * 60;

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub type Rgb = [u8; 3];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    pub tasks: Vec<Task>,
    pub next_id: u64,
    /// Stable, unique colour per project tag. Projects only exist while a task carries their tag.
    pub project_colors: BTreeMap<String, Rgb>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<SyncState>,
}

impl Default for Board {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            next_id: 1,
            project_colors: BTreeMap::new(),
            sync: None,
        }
    }
}

impl Board {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }

        let contents = fs::read_to_string(path)
            .with_context(|| format!("Could not read board at {}", path.display()))?;
        let mut board: Self = serde_json::from_str(&contents)
            .with_context(|| format!("Could not parse board at {}", path.display()))?;
        board.normalize();
        Ok(board)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not create {}", parent.display()))?;
        }
        let temp_path = path.with_extension("json.tmp");
        let contents = serde_json::to_vec_pretty(self).context("Could not encode board")?;
        fs::write(&temp_path, contents)
            .with_context(|| format!("Could not write {}", temp_path.display()))?;
        fs::rename(&temp_path, path)
            .with_context(|| format!("Could not move {} into place", temp_path.display()))?;
        Ok(())
    }

    fn normalize(&mut self) {
        for task in &mut self.tasks {
            if let Some((title, _)) = normalize_task_title(&task.title) {
                task.title = title;
            }
        }
        self.next_id = self
            .tasks
            .iter()
            .map(|task| task.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(self.next_id);
        self.sync_projects();
        self.rank();
    }

    /// Starts the clock on tasks that entered DONE and clears it on tasks that left.
    /// Returns whether anything changed.
    pub fn stamp_done(&mut self, now: u64) -> bool {
        let mut changed = false;
        for task in &mut self.tasks {
            let done_at = match task.column {
                Column::Done => task.done_at.or(Some(now)),
                _ => None,
            };
            changed |= task.done_at != done_at;
            task.done_at = done_at;
        }
        changed
    }

    /// Removes and returns tasks that have been in DONE for at least a day.
    pub fn take_expired(&mut self, now: u64) -> Vec<Task> {
        let expired = |task: &Task| {
            task.column == Column::Done
                && task
                    .done_at
                    .is_some_and(|at| now.saturating_sub(at) >= DONE_TTL_SECS)
        };
        if !self.tasks.iter().any(expired) {
            return Vec::new();
        }
        let (gone, kept) = std::mem::take(&mut self.tasks)
            .into_iter()
            .partition(expired);
        self.tasks = kept;
        for task in &gone {
            self.bury(task);
        }
        self.sync_projects();
        gone
    }

    pub fn remove(&mut self, task_id: u64) {
        if let Some(index) = self.tasks.iter().position(|task| task.id == task_id) {
            let task = self.tasks.remove(index);
            self.bury(&task);
            self.sync_projects();
        }
    }

    /// Remembers that a deleted task still has a synced copy to delete.
    fn bury(&mut self, task: &Task) {
        if let Some(link) = &task.link {
            self.add_tombstone(&link.id, link.completed);
        }
    }

    pub fn add_tombstone(&mut self, id: &str, completed: bool) {
        let sync = self.sync.get_or_insert_with(SyncState::default);
        if !sync.tombstones.iter().any(|tombstone| tombstone.id == id) {
            sync.tombstones.push(Tombstone {
                id: id.to_string(),
                completed,
            });
        }
    }

    pub fn tombstones(&self) -> &[Tombstone] {
        self.sync.as_ref().map_or(&[], |sync| &sync.tombstones)
    }

    /// Forgets links and tombstones that came from a different server, so its tasks are
    /// not mistaken for remote deletions on this one.
    pub fn bind_server(&mut self, server: &str) {
        if self.sync.as_ref().is_some_and(|sync| sync.server == server) {
            return;
        }
        for task in &mut self.tasks {
            task.link = None;
        }
        self.rank();
        self.sync = Some(SyncState {
            server: server.to_string(),
            ..SyncState::default()
        });
    }

    /// Projects currently in use, alphabetically, with their task counts.
    pub fn projects(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for task in &self.tasks {
            if let Some(project) = project_from_title(&task.title) {
                *counts.entry(project).or_default() += 1;
            }
        }
        counts.into_iter().collect()
    }

    pub fn project_color(&self, project: &str) -> Option<Rgb> {
        self.project_colors.get(project).copied()
    }

    /// Gives every tagged project a colour that differs from all others and forgets
    /// projects that no task references any more.
    pub fn sync_projects(&mut self) {
        let in_use: Vec<String> = self.projects().into_iter().map(|(name, _)| name).collect();
        self.project_colors.retain(|name, _| in_use.contains(name));

        // Repair accidental duplicates (e.g. a hand-edited board file).
        let mut seen: Vec<Rgb> = Vec::new();
        let mut duplicates = Vec::new();
        for (name, color) in &self.project_colors {
            if seen.contains(color) {
                duplicates.push(name.clone());
            } else {
                seen.push(*color);
            }
        }
        for name in duplicates {
            self.project_colors.remove(&name);
        }

        let mut rng = Rng::seeded();
        for name in in_use {
            if !self.project_colors.contains_key(&name) {
                let taken: Vec<Rgb> = self.project_colors.values().copied().collect();
                let color = distinct_color(&taken, &mut rng);
                self.project_colors.insert(name, color);
            }
        }
    }
}

/// Picks a random vivid colour whose hue is as far as possible from every colour already taken.
fn distinct_color(taken: &[Rgb], rng: &mut Rng) -> Rgb {
    let taken_hues: Vec<f32> = taken.iter().map(|rgb| hue_of(*rgb)).collect();
    let mut best = (f32::MIN, [255, 255, 255]);
    for _ in 0..48 {
        let hue = rng.unit() * 360.0;
        let saturation = 0.62 + rng.unit() * 0.25;
        let lightness = 0.60 + rng.unit() * 0.10;
        let color = hsl_to_rgb(hue, saturation, lightness);
        if taken.contains(&color) {
            continue;
        }
        let score = taken_hues
            .iter()
            .map(|other| {
                let diff = (hue - other).abs();
                diff.min(360.0 - diff)
            })
            .fold(360.0_f32, f32::min);
        if score > best.0 {
            best = (score, color);
        }
    }
    best.1
}

fn hue_of([r, g, b]: Rgb) -> f32 {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    if delta == 0.0 {
        return 0.0;
    }
    let hue = if max == r {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if max == g {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    hue.rem_euclid(360.0)
}

fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> Rgb {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let x = chroma * (1.0 - ((hue / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = lightness - chroma / 2.0;
    let (r, g, b) = match hue as u32 {
        0..=59 => (chroma, x, 0.0),
        60..=119 => (x, chroma, 0.0),
        120..=179 => (0.0, chroma, x),
        180..=239 => (0.0, x, chroma),
        240..=299 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let channel = |value: f32| ((value + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    [channel(r), channel(g), channel(b)]
}

struct Rng(u64);

impl Rng {
    fn seeded() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        Self(nanos ^ 0x9E37_79B9_7F4A_7C15 | 1)
    }

    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub fn normalize_project(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty()
        || name
            .chars()
            .any(|ch| ch == '[' || ch == ']' || ch.is_control())
        || name.chars().count() > 24
    {
        return None;
    }
    Some(name.to_uppercase())
}

/// Parses user input into a stored title. A leading `[name]` tags the task with a project.
pub fn normalize_task_title(input: &str) -> Option<(String, Option<String>)> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    if let Some(rest) = input.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            if let Some(project) = normalize_project(&rest[..end]) {
                let body = rest[end + 1..].trim();
                if body.is_empty() {
                    return None;
                }
                return Some((format!("[{project}] {body}"), Some(project)));
            }
        }
    }

    Some((input.to_string(), None))
}

pub fn project_from_title(title: &str) -> Option<String> {
    let rest = title.strip_prefix('[')?;
    let end = rest.find(']')?;
    let project = normalize_project(&rest[..end])?;
    if rest[end + 1..].trim().is_empty() {
        return None;
    }
    Some(project)
}

pub fn title_body(title: &str) -> &str {
    if project_from_title(title).is_some() {
        if let Some(end) = title.find(']') {
            return title[end + 1..].trim_start();
        }
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, title: &str) -> Task {
        Task {
            id,
            title: title.to_string(),
            ..Task::default()
        }
    }

    #[test]
    fn tags_become_projects() {
        assert_eq!(
            normalize_task_title("[api] ship it"),
            Some(("[API] ship it".to_string(), Some("API".to_string())))
        );
        assert_eq!(normalize_task_title("[api]"), None);
        assert_eq!(
            normalize_task_title("no tag"),
            Some(("no tag".to_string(), None))
        );
        assert_eq!(title_body("[API] ship it"), "ship it");
    }

    #[test]
    fn every_project_gets_a_unique_color() {
        let mut board = Board::default();
        for (index, name) in ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"]
            .iter()
            .enumerate()
        {
            board
                .tasks
                .push(task(index as u64, &format!("[{name}] work")));
            board.sync_projects();
        }
        let colors: Vec<_> = board.project_colors.values().collect();
        assert_eq!(colors.len(), 10);
        for (i, a) in colors.iter().enumerate() {
            for b in &colors[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn unused_projects_are_forgotten() {
        let mut board = Board::default();
        board.tasks.push(task(1, "[OLD] thing"));
        board.sync_projects();
        assert!(board.project_colors.contains_key("OLD"));
        board.tasks.clear();
        board.sync_projects();
        assert!(board.project_colors.is_empty());
    }

    #[test]
    fn done_tasks_expire_after_a_day() {
        // Boards written before `done_at` existed start the clock when first seen.
        let mut board: Board = serde_json::from_str(
            r#"{"tasks":[{"id":1,"title":"[X] old","column":"done"},{"id":2,"title":"open","column":"todo"}],"next_id":3}"#,
        )
        .unwrap();
        assert!(board.stamp_done(1_000));
        assert!(!board.stamp_done(2_000));
        assert!(board.take_expired(1_000 + DONE_TTL_SECS - 1).is_empty());

        // Leaving DONE resets the clock.
        board.tasks[0].column = Column::Going;
        assert!(board.stamp_done(3_000));
        board.tasks[0].column = Column::Done;
        board.stamp_done(4_000);
        assert!(board.take_expired(1_000 + DONE_TTL_SECS).is_empty());

        let gone = board.take_expired(4_000 + DONE_TTL_SECS);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].id, 1);
        assert_eq!(board.tasks.len(), 1);
    }

    #[test]
    fn boards_that_never_synced_keep_their_format() {
        let json =
            r#"{"tasks":[{"id":1,"title":"a","column":"todo"}],"next_id":2,"project_colors":{}}"#;
        let mut board: Board = serde_json::from_str(json).unwrap();
        board.remove(9);
        assert_eq!(serde_json::to_string(&board).unwrap(), json);
        board.remove(1);
        assert!(board.sync.is_none());
    }
}
