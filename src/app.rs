//! Application layer (htop's `CRT_*` event loop and `Action_*` handlers):
//! reads keyboard and mouse input, keeps the app state, and drives the
//! periodic re-scan of /proc.

use crate::proc_table::{Process, ProcessTable};
use crate::sys::{self, CpuTimes, MemInfo};
use crate::ui::{self, CpuHistory, SortBy};
use anyhow::Result;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, TableState};
use std::io::Stdout;
use std::time::{Duration, Instant};

/// How long to wait for input before re-scanning /proc.
const TICK: Duration = Duration::from_millis(1000);
/// Number of CPU% samples kept for the sparkline.
const HISTORY_CAP: usize = 60;

pub struct App {
    table: ProcessTable,
    processes: Vec<Process>,
    filtered: Vec<Process>,
    cpu_hist: CpuHistory,
    prev_cpu: Option<CpuTimes>,
    prev_cores: Option<Vec<CpuTimes>>,
    mem: MemInfo,
    load: sys::LoadAvg,
    uptime: u64,
    sort_by: SortBy,
    reverse: bool,
    filter: String,
    filtering: bool,
    show_help: bool,
    /// CPU% between the two most recent samples, for the meters.
    agg_pct: f64,
    core_pcts: Vec<f64>,
    state: TableState,
    /// PID the selection is pinned to, so it survives re-sorts and re-scans.
    selected_pid: Option<i32>,
    /// Height of the process-table area, refreshed on each draw.
    table_area: Rect,
    /// Rows visible in the table (for page up/down).
    visible_rows: u16,
    running: bool,
}

impl App {
    fn new() -> Self {
        let mem = sys::read_meminfo();
        let mut table = ProcessTable::new();
        let processes = table.scan(mem.total_kb);
        Self {
            table,
            processes,
            filtered: Vec::new(),
            cpu_hist: CpuHistory::new(),
            prev_cpu: None,
            prev_cores: None,
            mem,
            load: sys::read_loadavg(),
            uptime: sys::read_uptime(),
            sort_by: SortBy::Cpu,
            reverse: true,
            filter: String::new(),
            filtering: false,
            show_help: false,
            agg_pct: 0.0,
            core_pcts: Vec::new(),
            state: TableState::default(),
            selected_pid: None,
            table_area: Rect::default(),
            visible_rows: 1,
            running: true,
        }
    }

    /// Re-read /proc and refresh every derived field.
    fn refresh(&mut self) {
        self.mem = sys::read_meminfo();
        self.processes = self.table.scan(self.mem.total_kb);
        self.load = sys::read_loadavg();
        self.uptime = sys::read_uptime();

        // CPU sample for the meters and sparkline.
        if let Ok((agg, cores)) = sys::read_cpu_times() {
            if let Some(prev) = self.prev_cpu {
                self.agg_pct = sys::cpu_percent(&prev, &agg);
                self.core_pcts = cores
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        self.prev_cores
                            .as_ref()
                            .and_then(|pc| pc.get(i))
                            .map(|p| sys::cpu_percent(p, c))
                            .unwrap_or(0.0)
                    })
                    .collect();
                self.cpu_hist.push(self.agg_pct, HISTORY_CAP);
            }
            self.prev_cpu = Some(agg);
            self.prev_cores = Some(cores);
        }

        self.apply_filter_and_sort();
    }

    fn apply_filter_and_sort(&mut self) {
        let mut v: Vec<Process> = self
            .processes
            .iter()
            .filter(|p| ui::matches_filter(p, &self.filter))
            .cloned()
            .collect();
        ui::sort_processes(&mut v, self.sort_by, self.reverse);
        self.filtered = v;
    }

    /// Keep the selection on the same PID across scans and re-sorts.
    /// `selected_pid` is the source of truth: the table state's index can be
    /// stale between a re-sort and the next sync, so reading it first would
    /// select the wrong process.
    fn sync_selection(&mut self) {
        let pid = self.selected_pid.or_else(|| {
            self.state.selected().and_then(|i| self.filtered.get(i)).map(|p| p.pid)
        });
        #[allow(clippy::collapsible_if)]
        if let Some(pid) = pid {
            if let Some(idx) = self.filtered.iter().position(|p| p.pid == pid) {
                self.state.select(Some(idx));
                self.selected_pid = Some(pid);
                return;
            }
        }
        // Selection lost: fall back to the first row.
        if !self.filtered.is_empty() {
            self.state.select(Some(0));
            self.selected_pid = Some(self.filtered[0].pid);
        } else {
            self.state.select(None);
            self.selected_pid = None;
        }
    }

    fn page_size(&self) -> u16 {
        self.visible_rows.max(1)
    }

    fn move_selection(&mut self, delta: i32) {
        let n = self.filtered.len() as i32;
        if n == 0 {
            return;
        }
        let cur = self.state.selected().unwrap_or(0) as i32;
        let next = (cur + delta).clamp(0, n - 1);
        self.state.select(Some(next as usize));
        self.selected_pid = self.filtered.get(next as usize).map(|p| p.pid);
    }

    fn select_first(&mut self) {
        if !self.filtered.is_empty() {
            self.state.select(Some(0));
            self.selected_pid = Some(self.filtered[0].pid);
        }
    }

    fn select_last(&mut self) {
        if !self.filtered.is_empty() {
            let last = self.filtered.len() - 1;
            self.state.select(Some(last));
            self.selected_pid = Some(self.filtered[last].pid);
        }
    }

    fn page_down(&mut self) {
        self.move_selection(self.page_size() as i32);
    }

    fn page_up(&mut self) {
        self.move_selection(-(self.page_size() as i32));
    }

    fn set_sort(&mut self, by: SortBy, reverse: bool) {
        self.sort_by = by;
        self.reverse = reverse;
        self.apply_filter_and_sort();
        self.sync_selection();
    }

    fn cycle_sort(&mut self) {
        let by = self.sort_by.next();
        self.set_sort(by, self.reverse);
    }

    fn toggle_reverse(&mut self) {
        self.reverse = !self.reverse;
        self.apply_filter_and_sort();
        self.sync_selection();
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filtering = false;
                    self.filter.clear();
                    self.apply_filter_and_sort();
                    self.sync_selection();
                }
                KeyCode::Enter => {
                    self.filtering = false;
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.apply_filter_and_sort();
                    self.sync_selection();
                }
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.apply_filter_and_sort();
                    self.sync_selection();
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.running = false,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.running = false
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.page_up(),
            KeyCode::PageDown => self.page_down(),
            KeyCode::Home => self.select_first(),
            KeyCode::End => self.select_last(),
            KeyCode::Char('/') | KeyCode::Char('f') => {
                self.filtering = true;
                self.filter.clear();
            }
            KeyCode::Char('s') => self.cycle_sort(),
            KeyCode::Char('r') => self.toggle_reverse(),
            KeyCode::Char('P') => self.set_sort(SortBy::Pid, false),
            KeyCode::Char('M') => self.set_sort(SortBy::Mem, true),
            KeyCode::Char('T') => self.set_sort(SortBy::Time, true),
            KeyCode::Char('C') => self.set_sort(SortBy::Cpu, true),
            KeyCode::Char('h') | KeyCode::Char('?') => self.show_help = !self.show_help,
            KeyCode::Char('u') => {
                // Untag: drop the filter (htop's "undo filter").
                self.filter.clear();
                self.apply_filter_and_sort();
                self.sync_selection();
            }
            _ => {}
        }
    }

    fn handle_mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
        // The process table occupies the area below the meters; the first
        // line inside it is the header, so data row i is at area.y + 2 + i.
        let area = self.table_area;
        if area.is_empty() || row < area.y || row >= area.bottom() {
            return;
        }
        let data_top = area.y + 2; // border + header
        if row < data_top {
            return;
        }
        // The table scrolls: the clicked row is offset rows below the top of
        // the visible data area, not (row - data_top) absolute.
        let clicked = (self.state.offset() as u16 + (row - data_top)) as usize;
        if clicked >= self.filtered.len() {
            return;
        }
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.state.select(Some(clicked));
                self.selected_pid = self.filtered.get(clicked).map(|p| p.pid);
            }
            MouseEventKind::ScrollDown => {
                // Page the view by moving the selection a full page down; the
                // render then auto-scrolls to keep the selected row visible.
                self.page_down();
            }
            MouseEventKind::ScrollUp => {
                // scroll_up_by alone would move the selection up while the
                // offset stays pinned, leaving the highlight off-screen when
                // scrolling up from the bottom. page_up moves the selection a
                // full page up, so the render keeps it visible and the view
                // actually scrolls.
                self.page_up();
            }
            _ => {}
        }
        let _ = column;
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let chunks = Layout::vertical([Constraint::Length(6), Constraint::Min(0)]).split(area);

        ui::draw_meters(
            f,
            chunks[0],
            &self.cpu_hist,
            self.agg_pct,
            &self.core_pcts,
            &self.mem,
            &self.load,
            self.uptime,
            self.processes.len(),
        );

        self.table_area = chunks[1];
        // The table block is 1 border row on top + 1 header row, so the
        // visible data rows are height - 2; keep 1 more row of slack for the
        // bottom border.
        self.visible_rows = chunks[1].height.saturating_sub(3).max(1);

        let table = ui::process_table(&self.filtered, self.sort_by, self.reverse, &self.filter);
        f.render_stateful_widget(table, chunks[1], &mut self.state);

        if self.filtering {
            self.draw_filter_bar(f, area);
        }
        if self.show_help {
            self.draw_help(f, area);
        }
    }

    fn draw_filter_bar(&self, f: &mut Frame, area: Rect) {
        let bar = Paragraph::new(Line::from(vec![
            Span::styled(" Filter: ", Style::new().fg(Color::Yellow)),
            Span::styled(
                format!("/{}", self.filter),
                Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
            ),
        ]))
        .block(
            Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(Color::Yellow)),
        );
        let bar_area = Rect::new(
            area.x + 1,
            area.bottom().saturating_sub(2),
            area.width.saturating_sub(2),
            1,
        );
        f.render_widget(bar, bar_area);
    }

    fn draw_help(&self, f: &mut Frame, area: Rect) {
        let help = [
            "↑/k  up    ↓/j  down    PgUp/PgDn  page    Home/End  top/bottom",
            "/ or f  filter    s  cycle sort    r  reverse    u  clear filter",
            "P  sort by PID    M  by MEM%    T  by TIME+    C  by CPU%",
            "Mouse: click a row to select, wheel to scroll    h/?  help    q  quit",
        ];
        let text = help
            .into_iter()
            .map(|l| Line::from(Span::styled(l, Style::new().fg(Color::White))))
            .collect::<Vec<_>>();
        let popup = Paragraph::new(text).block(
            Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(Color::Cyan))
                .title(Line::from(" Help "))
                .title_style(Style::new().fg(Color::Cyan)),
        );
        let h = help.len() as u16 + 2;
        let w = 78.min(area.width.saturating_sub(4));
        // On terminals too small for the popup, skip it rather than render a
        // clipped box (Block itself guards empty areas, but a 1-row "popup"
        // is noise).
        if area.height < h || area.width < 20 {
            return;
        }
        let popup_area = centered_rect(w, h, area);
        f.render_widget(popup, popup_area);
    }
}

fn centered_rect(w: u16, h: u16, r: Rect) -> Rect {
    let x = r.x + (r.width.saturating_sub(w)) / 2;
    let y = r.y + (r.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}


/// Run the event loop until the user quits.
pub fn run(term: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let mut app = App::new();
    app.refresh();
    app.sync_selection();

    let mut last_tick = Instant::now();
    while app.running {
        term.draw(|f| app.draw(f))?;

        let timeout = TICK.saturating_sub(last_tick.elapsed());
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.handle_key(key),
                Event::Mouse(mouse) => app.handle_mouse(mouse.kind, mouse.column, mouse.row),
                _ => {}
            }
        }
        if last_tick.elapsed() >= TICK {
            app.refresh();
            app.sync_selection();
            last_tick = Instant::now();
        }
    }
    Ok(())
}