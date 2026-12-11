# minihtop

A minimal process viewer modeled on htop 3.5.3's architecture,
decomposed from the stripped `/usr/bin/htop` binary via REA/Ghidra
(871 functions recovered; see `DESIGN.md`).

Not htop: a single-file C program with raw-terminal rendering (no
ncurses), mirroring htop's module boundaries —

| htop (observed)          | minihtop              |
|--------------------------|-----------------------|
| `CRT_*`                  | `term_*` (raw mode)   |
| `Platform_*`, `LinuxProcess_*` | `sys_*`        |
| `ProcessTable_*`         | `proc_*`              |
| `Meter_*`, `MetersPanel_*` | meter row at top   |
| `Table_*`, `Row_*`       | process list rows     |
| `Panel_*`, `MainPanel_*` | main loop             |
| `ScreenManager_*`        | `main` loop only      |
| `Vector_*`, `Hashtable_*` | plain arrays        |

## Features

- `/proc` scan: PID, user, state, CPU%, MEM%, command line
- Meters: CPU bars per core + average, memory bar, load average, uptime, task count
- Sort by CPU% / MEM% / PID / TIME, toggle ascending/descending
- Filter by substring (`/`), kill (`k`, SIGTERM), `q` quit, `?` help

## Build & run

    make
    ./minihtop

Run in a real terminal (it puts the tty in raw mode).