use crate::{
    model::{normalize_task_title, project_from_title, unix_now, Board, Column, Rgb, Task},
    sync::{self, Change, Syncer, Update},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

pub enum Mode {
    Normal,
    /// A task is picked up; arrows carry it around until it is dropped.
    Carry {
        task_id: u64,
        snapshot: Vec<Task>,
        column: usize,
        rows: [usize; 3],
    },
    Input {
        task_id: Option<u64>,
        input: String,
        cursor: usize,
    },
    ConfirmDelete(u64),
}

pub struct App {
    pub board: Board,
    pub column: usize,
    pub rows: [usize; 3],
    pub mode: Mode,
    pub notice: Option<String>,
    pub quit: bool,
    /// Animation frame counter, advanced by the event loop.
    pub tick: u64,
    /// `None` unless sync is configured.
    pub sync: Option<Syncer>,
    data_path: PathBuf,
}

impl App {
    pub fn new(board: Board, data_path: PathBuf) -> Self {
        Self {
            board,
            column: 0,
            rows: [0; 3],
            mode: Mode::Normal,
            notice: None,
            quit: false,
            tick: 0,
            sync: None,
            data_path,
        }
    }

    pub fn column_tasks(&self, column: usize) -> impl Iterator<Item = &Task> {
        let column = Column::from_index(column);
        self.board
            .tasks
            .iter()
            .filter(move |task| task.column == column)
    }

    pub fn selected_task(&self) -> Option<&Task> {
        self.column_tasks(self.column).nth(self.rows[self.column])
    }

    pub fn carried_task_id(&self) -> Option<u64> {
        match self.mode {
            Mode::Carry { task_id, .. } => Some(task_id),
            _ => None,
        }
    }

    /// Project tag detected in the text being typed, with its colour if it already exists.
    pub fn input_project(&self) -> Option<(String, Option<Rgb>)> {
        let Mode::Input { input, .. } = &self.mode else {
            return None;
        };
        let (title, _) =
            normalize_task_title(input).or_else(|| normalize_task_title(&format!("{input} …")))?;
        let project = project_from_title(&title)?;
        let color = self.board.project_color(&project);
        Some((project, color))
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            if matches!(self.mode, Mode::Carry { .. }) {
                self.persist();
            }
            self.quit = true;
            return;
        }

        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.handle_normal(key),
            Mode::Carry {
                task_id,
                snapshot,
                column,
                rows,
            } => self.handle_carry(key, task_id, snapshot, column, rows),
            Mode::Input {
                task_id,
                input,
                cursor,
            } => self.handle_input(key, task_id, input, cursor),
            Mode::ConfirmDelete(task_id) => match key.code {
                KeyCode::Enter => self.remove_task(task_id),
                _ => self.notice = Some("kept".to_string()),
            },
        }
        self.clamp_rows();
    }

    fn handle_normal(&mut self, key: KeyEvent) {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.quit = true,

            // Shift + arrows moves the selected task directly.
            KeyCode::Left if shift => self.nudge_selected(|app, id| app.shift_column(id, -1)),
            KeyCode::Right if shift => self.nudge_selected(|app, id| app.shift_column(id, 1)),
            KeyCode::Up if shift => self.nudge_selected(|app, id| app.shift_row(id, -1)),
            KeyCode::Down if shift => self.nudge_selected(|app, id| app.shift_row(id, 1)),

            KeyCode::Left => self.column = self.column.saturating_sub(1),
            KeyCode::Right => self.column = (self.column + 1).min(2),
            KeyCode::Up => self.rows[self.column] = self.rows[self.column].saturating_sub(1),
            KeyCode::Down => self.rows[self.column] += 1,
            KeyCode::Home | KeyCode::PageUp => self.rows[self.column] = 0,
            KeyCode::End | KeyCode::PageDown => self.rows[self.column] = usize::MAX,

            KeyCode::Enter => {
                self.notice = None;
                self.mode = Mode::Input {
                    task_id: None,
                    input: String::new(),
                    cursor: 0,
                };
            }
            KeyCode::Tab => match self.selected_task().map(|t| (t.id, t.title.clone())) {
                Some((task_id, input)) => {
                    self.notice = None;
                    self.mode = Mode::Input {
                        task_id: Some(task_id),
                        cursor: input.chars().count(),
                        input,
                    };
                }
                None => self.notice = Some("nothing to edit here".to_string()),
            },
            KeyCode::Char(' ') => match self.selected_task().map(|task| task.id) {
                Some(task_id) => {
                    self.notice = None;
                    self.mode = Mode::Carry {
                        task_id,
                        snapshot: self.board.tasks.clone(),
                        column: self.column,
                        rows: self.rows,
                    };
                }
                None => self.notice = Some("nothing to move here".to_string()),
            },
            KeyCode::Backspace | KeyCode::Delete => match self.selected_task().map(|t| t.id) {
                Some(task_id) => self.mode = Mode::ConfirmDelete(task_id),
                None => self.notice = Some("nothing to delete here".to_string()),
            },
            _ => {}
        }
    }

    fn handle_carry(
        &mut self,
        key: KeyEvent,
        task_id: u64,
        snapshot: Vec<Task>,
        column: usize,
        rows: [usize; 3],
    ) {
        match key.code {
            KeyCode::Esc => {
                self.board.tasks = snapshot;
                self.column = column;
                self.rows = rows;
                self.notice = Some("move cancelled".to_string());
                return;
            }
            KeyCode::Char(' ') | KeyCode::Enter => {
                self.notice = Some(format!(
                    "dropped in {}",
                    Column::from_index(self.column).title()
                ));
                self.persist();
                return;
            }
            KeyCode::Left => self.shift_column(task_id, -1),
            KeyCode::Right => self.shift_column(task_id, 1),
            KeyCode::Up => self.shift_row(task_id, -1),
            KeyCode::Down => self.shift_row(task_id, 1),
            _ => {}
        }
        self.mode = Mode::Carry {
            task_id,
            snapshot,
            column,
            rows,
        };
    }

    fn handle_input(
        &mut self,
        key: KeyEvent,
        task_id: Option<u64>,
        mut input: String,
        mut cursor: usize,
    ) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if self.save_task(task_id, &input) {
                    return;
                }
            }
            KeyCode::Left => cursor = cursor.saturating_sub(1),
            KeyCode::Right => cursor = (cursor + 1).min(input.chars().count()),
            KeyCode::Home => cursor = 0,
            KeyCode::End => cursor = input.chars().count(),
            KeyCode::Backspace => delete_char_before(&mut input, &mut cursor),
            KeyCode::Delete => delete_char_at(&mut input, cursor),
            KeyCode::Char('u') if ctrl => {
                input.clear();
                cursor = 0;
            }
            KeyCode::Char(ch) if !ctrl => {
                self.notice = None;
                insert_char(&mut input, &mut cursor, ch);
            }
            _ => {}
        }
        self.mode = Mode::Input {
            task_id,
            input,
            cursor,
        };
    }

    fn nudge_selected(&mut self, action: impl FnOnce(&mut Self, u64)) {
        if let Some(task_id) = self.selected_task().map(|task| task.id) {
            action(self, task_id);
            self.persist();
        }
    }

    /// Moves a task into the neighbouring column, landing at the same row height.
    fn shift_column(&mut self, task_id: u64, direction: isize) {
        let Some(position) = self.board.tasks.iter().position(|task| task.id == task_id) else {
            return;
        };
        let from = self.board.tasks[position].column.index();
        let to = from as isize + direction;
        if !(0..=2).contains(&to) {
            return;
        }
        let to = to as usize;
        let row = self.rows[from];

        let mut task = self.board.tasks.remove(position);
        task.column = Column::from_index(to);
        let target: Vec<usize> = self
            .board
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.column.index() == to)
            .map(|(index, _)| index)
            .collect();
        let row = row.min(target.len());
        let insert_at = match target.get(row) {
            Some(index) => *index,
            None => target
                .last()
                .map(|index| index + 1)
                .unwrap_or(self.board.tasks.len()),
        };
        self.board.tasks.insert(insert_at, task);
        self.column = to;
        self.rows[to] = row;
    }

    /// Swaps a task with its neighbour above or below in the same column.
    fn shift_row(&mut self, task_id: u64, direction: isize) {
        let Some(task) = self.board.tasks.iter().find(|task| task.id == task_id) else {
            return;
        };
        let column = task.column;
        let indices: Vec<usize> = self
            .board
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.column == column)
            .map(|(index, _)| index)
            .collect();
        let Some(row) = indices
            .iter()
            .position(|index| self.board.tasks[*index].id == task_id)
        else {
            return;
        };
        let target = row as isize + direction;
        if target < 0 || target as usize >= indices.len() {
            return;
        }
        let target = target as usize;
        self.board.tasks.swap(indices[row], indices[target]);
        self.column = column.index();
        self.rows[self.column] = target;
    }

    fn save_task(&mut self, task_id: Option<u64>, input: &str) -> bool {
        let Some((title, _)) = normalize_task_title(input) else {
            self.notice = Some("type a title — [NAME] in front tags a project".to_string());
            return false;
        };

        let id = match task_id {
            Some(id) => match self.board.tasks.iter_mut().find(|task| task.id == id) {
                Some(task) => {
                    task.title = title;
                    self.notice = Some("task updated".to_string());
                    id
                }
                None => return true,
            },
            None => {
                let id = self.board.next_id;
                self.board.next_id = self.board.next_id.saturating_add(1);
                self.board.tasks.push(Task {
                    id,
                    title,
                    column: Column::from_index(self.column),
                    ..Task::default()
                });
                self.notice = Some(format!(
                    "task added to {}",
                    Column::from_index(self.column).title()
                ));
                id
            }
        };

        self.board.sync_projects();
        let row = self
            .column_tasks(self.column)
            .position(|task| task.id == id);
        if let Some(row) = row {
            self.rows[self.column] = row;
        }
        self.persist();
        true
    }

    fn remove_task(&mut self, task_id: u64) {
        self.board.remove(task_id);
        self.notice = Some("task deleted".to_string());
        self.persist();
    }

    /// Drops tasks that have sat in DONE for a day. Waits while a dialog is open or a
    /// task is being carried, so nothing disappears from under the cursor.
    pub fn clean_done(&mut self, now: u64) {
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        let stamped = self.board.stamp_done(now);
        let mut cleaned = 0;
        self.keep_selection(|board| cleaned = board.take_expired(now).len());
        if cleaned > 0 {
            self.notice = Some(format!("cleaned {cleaned} done"));
        }
        if stamped || cleaned > 0 {
            self.persist();
        }
    }

    /// Changes the board from the outside while the same tasks stay selected. The cursor
    /// follows its task into another column.
    fn keep_selection(&mut self, change: impl FnOnce(&mut Board)) {
        let mut selected = [0, 1, 2].map(|column| {
            self.column_tasks(column)
                .nth(self.rows[column])
                .map(|task| task.id)
        });
        let focused = selected[self.column];
        change(&mut self.board);
        if let Some(task) = self
            .board
            .tasks
            .iter()
            .find(|task| Some(task.id) == focused)
        {
            self.column = task.column.index();
            selected[self.column] = focused;
        }
        for (column, selected) in selected.into_iter().enumerate() {
            let row = self
                .column_tasks(column)
                .position(|task| Some(task.id) == selected);
            if let Some(row) = row {
                self.rows[column] = row;
            }
        }
        self.clamp_rows();
    }

    /// Moves sync along without blocking; called every frame.
    pub fn sync_tick(&mut self) {
        self.receive_sync();
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        if let Some(sync) = &mut self.sync {
            if sync.is_due() {
                sync.start_round(&self.board);
            }
        }
    }

    /// Takes in what the sync thread reported. Visible changes wait while a dialog is open
    /// or a task is being carried.
    fn receive_sync(&mut self) {
        let mut created = Vec::new();
        let mut finished = None;
        while let Some(update) = self.sync.as_mut().and_then(Syncer::receive) {
            match update {
                Update::Change(change @ Change::Created { .. }) => created.push(change),
                Update::Change(change) => {
                    if let Some(sync) = &mut self.sync {
                        sync.queue.push(change);
                    }
                }
                Update::Finished(result) => finished = Some(result),
                Update::Stopped => {
                    self.sync = None;
                    self.notice = Some("sync stopped, restart kantui to resume".to_string());
                }
            }
        }
        if !created.is_empty() {
            self.link_created(&created);
        }

        let Some(sync) = &mut self.sync else {
            return;
        };
        if matches!(self.mode, Mode::Normal) {
            let queue = std::mem::take(&mut sync.queue);
            if !queue.is_empty() {
                let now = unix_now();
                self.keep_selection(|board| {
                    for change in &queue {
                        change.apply(board, now);
                    }
                    board.sync_projects();
                });
                self.persist();
            }
        }
        if let Some(sync) = &mut self.sync {
            if let Some(result) = finished {
                sync.finish_round(result, &self.board);
            }
            if matches!(self.mode, Mode::Normal) && sync.notice.is_some() {
                self.notice = sync.notice.take();
            }
        }
    }

    /// Saves new server ids at once, whatever the mode, so a crash cannot upload a task twice.
    /// This changes nothing on screen.
    fn link_created(&mut self, created: &[Change]) {
        let now = unix_now();
        let apply = |board: &mut Board| created.iter().for_each(|change| change.apply(board, now));
        if let Mode::Carry { snapshot, .. } = &mut self.mode {
            // Cancelling the move must keep the links, and an undecided move stays out of
            // the file.
            std::mem::swap(&mut self.board.tasks, snapshot);
            apply(&mut self.board);
            let saved = self.board.save(&self.data_path);
            std::mem::swap(&mut self.board.tasks, snapshot);
            apply(&mut self.board);
            if let Err(error) = saved {
                self.notice = Some(format!("could not save board: {error:#}"));
            }
        } else {
            apply(&mut self.board);
            self.persist();
        }
    }

    /// Sends what is left before quitting. Returns false if changes are still unsent.
    pub fn finish_sync(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        self.mode = Mode::Normal;
        if let Some(sync) = &mut self.sync {
            sync.failures = 0;
        }
        loop {
            self.receive_sync();
            let Some(sync) = &mut self.sync else {
                return true;
            };
            if !sync::has_unsent(&self.board) {
                return true;
            }
            if Instant::now() >= deadline || (!sync.busy && sync.failures > 0) {
                return false;
            }
            if !sync.busy {
                sync.start_round(&self.board);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn clamp_rows(&mut self) {
        for column in 0..3 {
            let count = self.column_tasks(column).count();
            self.rows[column] = self.rows[column].min(count.saturating_sub(1));
        }
    }

    fn persist(&mut self) {
        self.board.stamp_done(unix_now());
        self.board.rank();
        if let Err(error) = self.board.save(&self.data_path) {
            self.notice = Some(format!("could not save board: {error:#}"));
        }
        if let Some(sync) = &mut self.sync {
            sync.touch(&self.board);
        }
    }
}

fn insert_char(input: &mut String, cursor: &mut usize, ch: char) {
    let byte_index = input
        .char_indices()
        .nth(*cursor)
        .map(|(index, _)| index)
        .unwrap_or(input.len());
    input.insert(byte_index, ch);
    *cursor += 1;
}

fn delete_char_before(input: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let byte_index = input
        .char_indices()
        .nth(*cursor - 1)
        .map(|(index, _)| index)
        .unwrap_or(input.len());
    input.remove(byte_index);
    *cursor -= 1;
}

fn delete_char_at(input: &mut String, cursor: usize) {
    if let Some((byte_index, _)) = input.char_indices().nth(cursor) {
        input.remove(byte_index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DONE_TTL_SECS;

    fn app() -> App {
        let dir = std::env::temp_dir().join(format!("kantui-test-{}", std::process::id()));
        App::new(Board::default(), dir.join("board.json"))
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            press(app, KeyCode::Char(ch));
        }
    }

    #[test]
    fn enter_creates_and_space_carries() {
        let mut app = app();
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "[web] first");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "second");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.column_tasks(0).count(), 2);
        assert_eq!(app.board.project_colors.len(), 1);
        assert_eq!(app.rows[0], 1);

        // pick up "second", carry it to GOING, drop it
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.column, 1);
        assert_eq!(app.selected_task().unwrap().title, "second");

        // cancelling a carry restores the board
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.column, 1);
        assert_eq!(app.column_tasks(2).count(), 0);

        // shift+up reorders
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Down);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        assert_eq!(app.column_tasks(0).count(), 1);

        // delete with confirmation
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.column_tasks(0).count(), 0);
        assert!(app.board.project_colors.is_empty());
    }

    #[test]
    fn cleaning_done_keeps_the_selection_and_waits_for_dialogs() {
        let mut app = app();
        for (id, done_at) in [(1, 0), (2, 500)] {
            app.board.tasks.push(Task {
                id,
                title: format!("task {id}"),
                column: Column::Done,
                done_at: Some(done_at),
                ..Task::default()
            });
        }
        app.column = 2;
        app.rows[2] = 1;

        press(&mut app, KeyCode::Tab);
        app.clean_done(DONE_TTL_SECS);
        assert_eq!(app.board.tasks.len(), 2);
        press(&mut app, KeyCode::Esc);

        app.clean_done(DONE_TTL_SECS);
        assert_eq!(app.board.tasks.len(), 1);
        assert_eq!(app.selected_task().unwrap().id, 2);
    }
}
