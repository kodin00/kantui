//! The order of tasks within their columns, as numbers that sync can merge.
//!
//! The order of `Board::tasks` is what the user sees and edits. Every client sorts a column by
//! position, then by server id, so [`Board::rank`] gives the tasks positions that say the same,
//! and [`Board::place`] moves a task to where its new position belongs.

use crate::model::{Board, Column, Task};

/// The Worker's distance between new todos, which leaves room to move others in between.
const STEP: i64 = 1 << 20;
/// Positions travel as JSON numbers, which JavaScript only reads exactly up to here.
const MAX_SAFE: i64 = (1 << 53) - 1;

fn is_safe(position: &i64) -> bool {
    (-MAX_SAFE..=MAX_SAFE).contains(position)
}

fn sort_key(task: &Task) -> (Option<i64>, Option<&str>) {
    let id = task.link.as_ref().map(|link| link.id.as_str());
    (task.position, id)
}

impl Board {
    /// Derives the positions from the order of the board, starting from what the server has and
    /// changing as little as possible: one moved task is one new position. Without a server that
    /// keeps an order there are no positions.
    pub fn rank(&mut self) {
        let synced = |task: &Task| task.link.as_ref().and_then(|link| link.position);
        let known = self.tasks.iter().filter_map(synced);
        if known.clone().next().is_none() {
            for task in &mut self.tasks {
                task.position = None;
            }
            return;
        }
        let known = known.filter(is_safe);
        let mut min = known.clone().min().unwrap_or(0);
        let mut max = known.max().unwrap_or(0);

        for column in Column::ALL {
            let mut tasks: Vec<&mut Task> = (self.tasks.iter_mut())
                .filter(|task| task.column == column)
                .collect();
            let mut positions = longest_run(&tasks);
            // Spread every remaining run of tasks evenly between its neighbours.
            let mut has_room = true;
            while let Some(from) = positions.iter().position(Option::is_none) {
                let len = positions[from..].iter().take_while(|p| p.is_none()).count();
                let count = len as i64;
                let low = from.checked_sub(1).and_then(|i| positions[i]);
                let (start, gap) = match (low, positions.get(from + len).copied().flatten()) {
                    (Some(low), Some(high)) => (low, (high - low) / (count + 1)),
                    (None, Some(_)) => (min - STEP * (count + 1), STEP),
                    (_, None) => (max, STEP),
                };
                let last = start + gap * count;
                has_room &= gap > 0 && is_safe(&(start + gap)) && is_safe(&last);
                for (i, position) in (1..).zip(&mut positions[from..from + len]) {
                    *position = Some(start + gap * i);
                }
                (min, max) = (min.min(start + gap), max.max(last));
            }

            // Without room somewhere, the whole column is numbered anew.
            for (i, (task, position)) in (1..).zip(tasks.iter_mut().zip(positions)) {
                task.position = if has_room { position } else { Some(STEP * i) };
            }
        }
    }

    /// Moves a task to where its position belongs in its column.
    pub fn place(&mut self, index: usize) {
        if self.tasks[index].position.is_none() {
            return;
        }
        let task = self.tasks.remove(index);
        let peer = |other: &Task| other.column == task.column;
        let above = |other: &Task| peer(other) && sort_key(other) < sort_key(&task);
        let at = match self.tasks.iter().rposition(above) {
            Some(above) => above + 1,
            None => (self.tasks.iter().position(peer)).unwrap_or(self.tasks.len()),
        };
        self.tasks.insert(at, task);
    }
}

/// The synced positions of the longest run of tasks that are already in order, and `None` for
/// the others. Tasks with nothing else to send count the most.
fn longest_run(tasks: &[&mut Task]) -> Vec<Option<i64>> {
    let key = |i: usize| {
        let link = tasks[i].link.as_ref()?;
        let position = link.position.filter(is_safe)?;
        Some((position, &link.id))
    };
    // The weight of the best run that ends at each task, and the task before it in that run.
    let mut runs: Vec<(usize, Option<usize>)> = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        let weight = match task.is_moved() || task.is_reordered() {
            true => 1,
            false => tasks.len() + 1,
        };
        let before = (0..i)
            .filter(|&j| key(j).is_some() && key(j) < key(i))
            .map(|j| (runs[j].0, Some(j)))
            .max();
        let (sum, before) = before.unwrap_or_default();
        runs.push((key(i).map_or(0, |_| sum + weight), before));
    }
    let mut positions = vec![None; tasks.len()];
    let mut next = (0..tasks.len()).max_by_key(|&i| runs[i].0);
    while let Some(i) = next {
        positions[i] = key(i).map(|(position, _)| position);
        next = runs[i].1;
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Link;

    /// A TODO column of linked tasks, titled like their ids.
    fn board(tasks: &[(&str, i64)]) -> Board {
        let mut board = Board::default();
        for (id, position) in tasks {
            let link = Link {
                id: id.to_string(),
                title: id.to_string(),
                completed: false,
                going: Some(false),
                position: Some(*position),
            };
            board.tasks.push(Task {
                title: id.to_string(),
                position: Some(*position),
                link: Some(link),
                ..Task::default()
            });
        }
        board
    }

    fn positions(board: &mut Board) -> Vec<i64> {
        board.rank();
        let positions = board.tasks.iter().map(|task| task.position.unwrap());
        positions.collect()
    }

    #[test]
    fn only_moved_tasks_get_new_positions() {
        let mut board = board(&[("a", 0), ("b", 100), ("c", 200), ("d", 300)]);
        assert_eq!(positions(&mut board), [0, 100, 200, 300]);

        // Row by row to the top and back, saving each time.
        let expected = [
            [0, 100, 150, 200],
            [0, 50, 100, 200],
            [-STEP, 0, 100, 200],
            [0, 50, 100, 200],
            [0, 100, 150, 200],
        ];
        for (row, expected) in [2, 1, 0, 1, 2].into_iter().zip(expected) {
            let from = board.tasks.iter().position(|task| task.title == "d");
            let task = board.tasks.remove(from.unwrap());
            board.tasks.insert(row, task);
            assert_eq!(positions(&mut board), expected);
        }
        let task = board.tasks.remove(2);
        board.tasks.push(task);
        assert_eq!(positions(&mut board), [0, 100, 200, 300]);

        // A task that arrives from another column gives way, not the ones already there.
        board.tasks[3].column = Column::Going;
        board.tasks[1].column = Column::Going;
        board.tasks[1].link.as_mut().unwrap().going = Some(true);
        board.tasks.swap(1, 3);
        assert_eq!(positions(&mut board), [0, -STEP, 200, 100]);
    }

    #[test]
    fn new_tasks_go_below_everything_on_the_board() {
        let mut board = board(&[("a", 0), ("b", 100)]);
        board.tasks[1].column = Column::Done;
        board.tasks.extend([Task::default(), Task::default()]);
        assert_eq!(positions(&mut board), [0, 100, 100 + STEP, 100 + 2 * STEP]);
    }

    #[test]
    fn a_full_gap_renumbers_its_column_only() {
        let mut board = board(&[("a", 7), ("b", 8), ("c", 20), ("d", 9)]);
        board.tasks[3].column = Column::Done;
        board.tasks.insert(1, Task::default());
        let expected = [STEP, 2 * STEP, 3 * STEP, 4 * STEP, 9];
        assert_eq!(positions(&mut board), expected);
        assert_eq!(positions(&mut board), expected);
    }

    #[test]
    fn ties_are_in_order_by_id() {
        let mut board = board(&[("a", 5), ("b", 5), ("c", 5)]);
        assert_eq!(positions(&mut board), [5, 5, 5]);
        board.tasks.swap(0, 2);
        assert_ne!(positions(&mut board), [5, 5, 5]);
        assert!(positions(&mut board)
            .windows(2)
            .all(|pair| pair[0] <= pair[1]));

        board.tasks[1].position = Some(5);
        board.tasks[1].link.as_mut().unwrap().position = Some(5);
        for id in ["c", "a", "b"] {
            let index = board.tasks.iter().position(|task| task.title == id);
            let task = &mut board.tasks[index.unwrap()];
            task.position = Some(5);
            board.place(index.unwrap());
        }
        let titles: Vec<_> = board.tasks.iter().map(|task| &task.title).collect();
        assert_eq!(titles, ["a", "b", "c"]);
    }

    #[test]
    fn positions_stay_exact_in_javascript() {
        for tasks in [
            [("a", MAX_SAFE - 1), ("b", 3)],
            [("a", MAX_SAFE), ("b", MAX_SAFE)],
            [("b", i64::MIN), ("a", i64::MAX)],
            [("b", -MAX_SAFE), ("a", -MAX_SAFE)],
        ] {
            let mut board = board(&tasks);
            board.tasks.insert(0, Task::default());
            board.tasks.push(Task::default());
            let positions = positions(&mut board);
            assert!(positions.iter().all(is_safe), "{positions:?}");
            assert!(positions.is_sorted(), "{positions:?}");
        }
    }
}
