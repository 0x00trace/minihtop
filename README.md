# minihtop

A minimal process viewer modeled on htop 3.5.3's architecture,
decomposed from the stripped `/usr/bin/htop` binary via REA/Ghidra
(871 functions recovered; see `DESIGN.md`), reimplemented in Rust with
ratatui and crossterm.

| htop (observed)          | minihtop              |
|--------------------------|-----------------------|
| `CRT_*`                  | `app` + `ui` (ratatui) |
| `Platform_*`, `LinuxProcess_*` | `sys_*`        |
| `ProcessTable_*`         | `proc_table`          |
| `Meter_*`, `MetersPanel_*` | meter row at top    |
| `Table_*`, `Row_*`       | process list rows     |
| `Panel_*`, `MainPanel_*` | main loop             |
| `ScreenManager_*`        | `main` loop only      |
| `Vector_*`, `Hashtable_*` | plain arrays         |

## Features

- `/proc` scan: PID, user, state, PRI, CPU%, MEM%, TIME+, command line
  (invalid UTF-8 in argv is replaced, not mangled)
- Meters: CPU bars per core + average, memory bar, load average,
  uptime (with days), task count
- Sort by PID / MEM / TIME / CPU (`P` `M` `T` `C`), `s` cycles the sort
  column, `r` toggles ascending/descending
- Filter by substring (`/` or `f`), `u` clears it, `q` quits, `h`/`?`
  shows help
- Mouse support: click a row to select it (scroll-offset aware),
  scroll wheel to page through the table

The earlier single-file C version (`minihtop.c`, `Makefile`) is kept at
the repo root for provenance; it is no longer built.

## Build & run

    cargo build --release
    ./target/release/minihtop

Run in a real terminal (the TUI takes over the screen).

## Keys

| Key             | Action                          |
|-----------------|---------------------------------|
| `↑` / `↓`, `j` / `k` | move selection           |
| `PgUp` / `PgDn` | page through the table          |
| `Home` / `End`  | first / last row                |
| `/` or `f`      | filter by substring             |
| `u`             | clear the filter                |
| `s`             | cycle sort column               |
| `r`             | reverse sort order              |
| `P` `M` `T` `C` | sort by PID / MEM / TIME / CPU  |
| mouse click     | select row (offset-aware)       |
| mouse wheel     | page the table                  |
| `h` / `?`       | toggle help                     |
| `q`             | quit                            |
| `Ctrl-C`        | quit                            |

## Tests

    cargo test