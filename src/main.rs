#![cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("Kantui supports macOS and Linux only.");

mod app;
mod fire;
mod model;
mod order;
mod sync;
mod ui;
mod update;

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
    env,
    io::{self, Stdout},
    path::PathBuf,
    time::{Duration, Instant},
};

const FRAME_MS: u128 = 60;
/// How long quitting may take to send the last changes.
const SYNC_ON_QUIT: Duration = Duration::from_secs(3);

const USAGE: &str = "\
Usage:
  kantui               open the board
  kantui update        install the latest release
  kantui version       show the installed version
  kantui sync setup    sync the board with a todo Worker
  kantui sync status   show where it syncs to
  kantui sync off      stop syncing and keep the tasks";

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
    let args: Vec<_> = env::args_os().skip(1).collect();
    let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    match args[..] {
        [] => open_board(),
        ["update"] => update::update(),
        ["version" | "-V" | "--version"] => {
            println!("kantui {}", update::version());
            Ok(())
        }
        ["sync", "setup"] => sync::setup(),
        ["sync", "status"] => sync::status(),
        ["sync", "off"] => sync::off(),
        ["help" | "-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        // Arguments are not echoed: one of them might be a key.
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn open_board() -> Result<()> {
    let data_path = data_path()?;
    let is_first_run = !data_path.exists();
    let board = Board::load(&data_path)?;
    if is_first_run {
        board.save(&data_path)?;
    }

    let mut app = App::new(board, data_path);
    // A sync problem never keeps the board from opening.
    if let Err(error) = start_sync(&mut app) {
        app.notice = Some(format!("sync is off: {error:#}"));
    }
    let mut session = TerminalSession::start()?;
    let result = run(&mut session.terminal, &mut app);
    drop(session);
    if !app.finish_sync(SYNC_ON_QUIT) {
        eprintln!("kantui: some changes are not synced yet, they go out next time");
    }
    result
}

fn start_sync(app: &mut App) -> Result<()> {
    if let Some((config, _)) = sync::Config::load()? {
        app.board.bind_server(&config.url);
        app.sync = Some(sync::Syncer::start(sync::HttpApi::new(config))?);
    }
    Ok(())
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
        app.sync_tick();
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
