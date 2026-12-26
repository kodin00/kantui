# Kantui

[![CI](https://github.com/kodin00/kantui/actions/workflows/ci.yml/badge.svg)](https://github.com/kodin00/kantui/actions/workflows/ci.yml)

A small keyboard-first Kanban board for macOS and Linux terminals.

## Install

macOS or Linux (x86_64 / arm64), detected automatically:

```sh
curl -fsSL https://raw.githubusercontent.com/kodin00/kantui/master/install.sh | sh
```

The binary goes to `/usr/local/bin` if writable, otherwise `~/.local/bin`. Set `KANTUI_INSTALL_DIR` to choose another folder.

## Build from source

```sh
cargo run
```

Kantui saves the board automatically as JSON in the platform's user data directory (`~/Library/Application Support/kantui/board.json` on macOS, or `$XDG_DATA_HOME/kantui/board.json` on Linux, falling back to `~/.local/share/kantui/board.json`).

## Keys

| Key | Action |
| --- | --- |
| `←` `→` | Pick a column |
| `↑` `↓` | Pick a task |
| `Enter` | New task in the current column |
| `Tab` | Edit the selected task |
| `Space` | Pick up the selected task; `←` `→` carry it to another column, `↑` `↓` reorder, `Space`/`Enter` drop, `Esc` cancel |
| `Shift` + arrows | Move the selected task instantly |
| `Backspace` / `Delete` | Delete the selected task (`Enter` confirms, `Esc` keeps it) |
| `Esc` | Quit (or cancel whatever dialog is open) |

## Done tasks

Tasks are deleted automatically once they have been in DONE for a day. Moving a task out of DONE resets its clock.

## Projects

Start a task title with a tag and it belongs to that project:

```text
[API] fix login redirect
```

There is no project screen. A project exists while at least one task carries its tag, and each project gets its own random colour, never the same as another project's.
