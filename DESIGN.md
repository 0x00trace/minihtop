# htop 3.5.3 design decomposition (from /usr/bin/htop)

Source: REA + Ghidra 12.2 analysis of the Arch Linux `htop` 3.5.3-1-arch
binary (SHA-256 `86de22c675362a7f871accc35f98253d4631aea5b6522ffca305032915f66501`,
stripped, 871 Ghidra functions, 1,929 defined strings). Names below are
the recovered function/label names, not original source.

## Layer map (top to bottom)

1. **CRT / terminal** — `CRT_init`, `CRT_done`, `CRT_readKey`,
   `CRT_enableDelay`/`CRT_disableDelay`, `CRT_setColors`, `CRT_setMouse`,
   `CRT_handleSIGSEGV` (+ "Error information: A signal %d..." crash dialog
   strings, `backtrace`/`backtrace_symbols_fd` imports). Raw tty mode,
   key reading with escape-delay handling, color pairs, signal handlers.
   ncurses calls (`initscr`, `wgetch`, `wrefresh`, `halfdelay`, `keypad`)
   do the rendering.

2. **Platform** — `Platform_init`/`Platform_done`,
   `Platform_setCPUValues` (parses `/proc/stat` — "cpu %16llu..." and
   "cpu%4u ..." format strings observed), `Platform_setMemoryValues`,
   `Platform_getLoadAverage` (`/proc/loadavg`), `Platform_getUptime`
   (`/proc/uptime`), `Platform_getMaxPid`
   (`/proc/sys/kernel/pid_max`), `Platform_getPressureStall` (PSI),
   `Platform_getProcessEnv`, `Platform_getProcessLocks`, plus optional
   backends resolved at runtime via `dlopen`/`dlsym` (libsensors, sd-bus
   `sd_bus_open_user` for Systemd meters, libnl for network I/O, ZFS arc).

3. **Data model** — three collection primitives:
   - `Vector_*` — dynamic array (add/remove/insert/sort/splice/compact).
   - `Hashtable_*` — hash map keyed by pid.
   - `ListItem_*` / `ScreenListItem` / `CheckItem` — labeled rows used by
     panels, screens, settings and meters.
   - `RichString_*` — width/color-aware string builder for rendering.

4. **Process table** — `ProcessTable_new`/`ProcessTable_goThroughEntries`
   walk `/proc`; `LinuxProcess_new`, `Process_updateComm`,
   `Process_updateCmdline`, `Process_updateExe`, `Process_fillStarttimeBuffer`
   fill one process from `/proc/[pid]/{stat,status,cmdline}`;
   `Process_compare*` and `Row_*` sort/print fields;
   `DynamicColumns_*` add runtime-computed columns.

5. **Meters** — a class registry (observed as `*Meter_class` strings:
   `CPUMeter_class`, `AllCPUsMeter_class`, `LeftCPUs/RightCPUs{,2,4,8}Meter_class`,
   `MemoryMeter_class`, `MemorySwapMeter_class`, `LoadAverageMeter_class`,
   `LoadMeter_class`, `TasksMeter_class`, `UptimeMeter`/`SecondsUptimeMeter_class`,
   pressure-stall meters, ZFS/GPU/systemd meters). Each meter draws a
   labeled bar/graph ("CPU usage bar: ", "Memory bar:    ", ...).
   `Header_new`/`Header_updateData`/`Header_draw` lay meters into a header
   grid; `MetersPanel_*` manages them.

6. **Screens & panels** — `ScreenManager_*` owns a stack of screens;
   `Panel_*` is the generic scrolling list (select/move/insert/prune,
   typing-select, color). Built-in screens: `MainPanel` (the process list,
   a `Table_*` with columns), `InfoScreen`, `CommandScreen`, `EnvScreen`,
   `OpenFilesScreen`, `TraceScreen` (ptrace), setup dialogs
   (`Setup_*`/`*Panel_new`: Colors, Meters, Columns, DisplayOptions,
   ScreenTabs...), and a `FunctionBar` for key hints.

7. **Settings** — `Settings_*` read/write a config file
   (`hide_userland_threads=%d%c` style key=value strings observed),
   `Machine_populateTablesFromSettings`, `Settings_enableReadonly`.

8. **Actions & input** — `Action_*` (sort key, tree mode, user-only,
   screen tab, bindings), key dispatch per panel, `LineEditor_*` for
   text input, `History_*` for command history.

## Design ideas worth stealing

- One interface (`Panel`) for every list; screens are just panel stacks.
- Meters as pluggable classes with a registry → header layout is data, not code.
- Process table = hashtable(pid) + vector(display order); display order is
  rebuilt from sort key each tick instead of re-sorting incrementally.
- All platform specifics behind `Platform_*` names so binaries for
  Linux/macOS/FreeBSD share the UI code.
- Crash handler prints setting + backtrace info and exits instead of dying silently.

## minihtop mapping

minihtop keeps ideas 1, 4, 5, 6 (one panel), 7 (in-memory only) and drops
ncurses for direct ANSI escapes, dlopen backends, ptrace, and the dialog
system. See README.md for the feature list.