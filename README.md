# Kantui

[![CI](https://github.com/kodin00/kantui/actions/workflows/ci.yml/badge.svg)](https://github.com/kodin00/kantui/actions/workflows/ci.yml)

A small keyboard-first Kanban board for macOS and Linux terminals.

## Install

macOS or Linux (x86_64 / arm64), detected automatically:

```sh
curl -fsSL https://raw.githubusercontent.com/kodin00/kantui/master/install.sh | sh
```

The binary goes to `/usr/local/bin` if writable, otherwise `~/.local/bin`. Set `KANTUI_INSTALL_DIR` to choose another folder.

## Update

```sh
kantui update
```

It replaces the installed binary with the latest release, or does nothing if you already have it. `kantui version` shows what is installed.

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

## Sync (optional)

Kantui can share its tasks with other devices through a small todo API, such as a Cloudflare Worker at `https://todo.example.workers.dev`. Without this setup it never touches the network.

```sh
kantui sync setup    # asks for the Worker URL and the write key, then checks them
kantui sync status   # shows the server, never the key
kantui sync off      # forgets the URL and key, keeps the tasks
```

- Changes are sent about a second after you make them, other devices' changes arrive within a minute, and quitting waits up to 3 seconds for unsent changes. Offline edits are kept and sent later.
- Titles, columns and the order within each column sync. When a server learns about GOING and the order later on, tasks in GOING stay there and the order on your board wins.
- With a server that only knows titles and completion, GOING and the order stay on this device.
- A task that is moved here and finished elsewhere at the same time ends up in DONE, unless it was reopened here.
- Cleaning up DONE also deletes the synced copy. Tasks completed elsewhere over a day before Kantui first sees them are not imported or deleted.
- Deleting a task on one device deletes it on the others, unless Kantui has an unsent new title or column for it. When both sides edit the same task, unsent edits win too. Titles over 160 characters stay on this device.
- A read key cannot send changes, so use the write key. It is saved in a file only you can read, `kantui/sync.json` in the user config directory. `KANTUI_SYNC_URL` and `KANTUI_SYNC_KEY` together override that file.

The server needs a bearer-protected `/api/todos` with `GET` (`limit` and `offset`, returning `todos` and `next_offset`) and `POST`, plus `GET`, `PATCH` and `DELETE` on `/api/todos/{id}`. A todo has `id`, `title`, `completed` and `updated_at`, and optionally `going` and `position`, an integer that sorts each column from low to high.

## Projects

Start a task title with a tag and it belongs to that project:

```text
[API] fix login redirect
```

There is no project screen. A project exists while at least one task carries its tag, and each project gets its own random colour, never the same as another project's.
