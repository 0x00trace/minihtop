//! minihtop — a beautiful, mouse-friendly process viewer.
//!
//! Architecture mirrors htop 3.5.3's recovered design (see ../DESIGN.md):
//!
//!   CRT_*            -> app::{terminal setup, event loop}
//!   Platform_*       -> sys::{/proc/stat, loadavg, uptime, meminfo}
//!   ProcessTable_*   -> proc_table::{scan, Process}
//!   Meter_*          -> ui::meters
//!   Panel_*/Table_*  -> ui::process_list
//!
//! Rendering is ratatui; input and mouse are crossterm; process data is
//! parsed straight from /proc (no procfs needed at runtime beyond types).

mod app;
mod proc_table;
mod sys;
mod ui;

use anyhow::{Context, Result};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::{Stdout, stdout};

fn main() -> Result<()> {
    let mut term = setup_terminal()?;
    let result = app::run(&mut term);
    teardown_terminal(&mut term)?;
    result
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode().context("enable raw mode")?;
    let mut out = stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture).context("enter alt screen")?;
    let backend = CrosstermBackend::new(out);
    let mut term = Terminal::new(backend).context("create terminal")?;
    term.hide_cursor()?;
    Ok(term)
}

fn teardown_terminal(term: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(
        term.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    term.show_cursor()?;
    Ok(())
}