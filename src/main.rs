#![cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("Kantui supports macOS and Linux only.");

mod app;
mod fire;
mod model;
mod ui;

use anyhow::{Context, Result};
use app::App;
use crossterm::{
    event::{self, Event, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use model::{unix_now, Board};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::{
    io::{self, Stdout},
    path::PathBuf,
    time::{Duration, Instant},
};

const FRAME_MS: u128 = 60;

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalSession {
    fn start() -> Result<Self> {
        enable_raw_mode().context("Could not enable terminal raw mode")?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide) {
            let _ = disable_raw_mode();
            return Err(error).context("Could not enter alternate screen");
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = match Terminal::new(backend) {
            Ok(terminal) => terminal,
            Err(error) => {
                let _ = disable_raw_mode();
                let _ = execute!(io::stdout(), crossterm::cursor::Show, LeaveAlternateScreen);
                return Err(error).context("Could not initialize terminal UI");
            }
        };
        Ok(Self { terminal })
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            crossterm::cursor::Show,
            LeaveAlternateScreen
        );
    }
}

fn main() -> Result<()> {
    let data_path = data_path()?;
    let is_first_run = !data_path.exists();
    let board = Board::load(&data_path)?;
    if is_first_run {
        board.save(&data_path)?;
    }

    let mut app = App::new(board, data_path);
    let mut session = TerminalSession::start()?;
    let result = run(&mut session.terminal, &mut app);
    drop(session);
    result
}

fn data_path() -> Result<PathBuf> {
    let base = dirs::data_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".local").join("share")))
        .context("Could not find a user data directory")?;
    Ok(base.join("kantui").join("board.json"))
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>, app: &mut App) -> Result<()> {
    let start = Instant::now();
    loop {
        app.tick = (start.elapsed().as_millis() / FRAME_MS) as u64;
        app.clean_done(unix_now());
        terminal.draw(|frame| ui::draw(frame, app))?;
        if app.quit {
            break;
        }
        if event::poll(Duration::from_millis(FRAME_MS as u64))? {
            if let Event::Key(key) = event::read()? {
                if key.code == KeyCode::Null {
                    continue;
                }
                app.handle_key(key);
            }
        }
    }
    Ok(())
}
