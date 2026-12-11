//! UI layer (htop's `Meter_*` and `Panel_*`/`Table_*`): everything that
//! paints the screen. `draw_meters` renders the CPU/memory/load meters at the
//! top; `ProcessList` renders the sortable, filterable process table below.

use crate::proc_table::Process;
use crate::sys::{LoadAvg, MemInfo, human_bytes};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Gauge, Paragraph, Row, Sparkline, Table};
use ratatui::Frame;

// ---------------------------------------------------------------- colors

/// htop-style palette: green for good, yellow for warm, red for hot.
fn cpu_color(pct: f64) -> Color {
    match pct {
        p if p < 50.0 => Color::Green,
        p if p < 80.0 => Color::Yellow,
        _ => Color::Red,
    }
}

fn mem_color(used_pct: f64) -> Color {
    match used_pct {
        p if p < 60.0 => Color::Cyan,
        p if p < 85.0 => Color::Yellow,
        _ => Color::Red,
    }
}

fn state_color(state: char) -> Color {
    match state {
        'R' => Color::Green,
        'S' => Color::White,
        'D' | 'U' => Color::Yellow,
        'Z' => Color::Red,
        'T' => Color::DarkGray,
        _ => Color::Gray,
    }
}

/// A dimmed rounded border used for every panel.
fn panel_border(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(Color::DarkGray))
        .title(title)
        .title_style(Style::new().fg(Color::DarkGray))
}

// ---------------------------------------------------------------- meters

/// Rolling CPU% history (aggregate + per core), one entry per sample.
pub struct CpuHistory {
    pub per_core: Vec<Vec<u64>>,
    pub aggregate: Vec<u64>,
}

impl CpuHistory {
    pub fn new(n_cores: usize) -> Self {
        Self {
            per_core: vec![Vec::new(); n_cores],
            aggregate: Vec::new(),
        }
    }

    /// Push one sample; keeps the most recent `cap` entries. Percentages are
    /// rounded, not truncated, so 49.7% does not read as 49%.
    pub fn push(&mut self, agg_pct: f64, core_pcts: &[f64], cap: usize) {
        push_capped(&mut self.aggregate, agg_pct.round().max(0.0) as u64, cap);
        for (i, v) in core_pcts.iter().enumerate() {
            if let Some(row) = self.per_core.get_mut(i) {
                push_capped(row, v.round().max(0.0) as u64, cap);
            }
        }
    }
}

fn push_capped(v: &mut Vec<u64>, x: u64, cap: usize) {
    v.push(x);
    if v.len() > cap {
        v.remove(0);
    }
}

/// One CPU meter: the panel block, its `percentage + bar` text, and the style.
fn cpu_meter(label: &str, pct: f64, color: Color) -> (Block<'static>, String, Style) {
    let block = panel_border(Line::from(label.to_string()));
    let pct_str = format!("{:4.1}%", pct.clamp(0.0, 100.0));
    let bar_width = 10usize; // fixed-width bar keeps the row compact
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * bar_width as f64).round() as usize;
    let mut bar = String::with_capacity(bar_width + pct_str.len());
    bar.push_str(&pct_str);
    for i in 0..bar_width {
        bar.push(if i < filled { '█' } else { '░' });
    }
    let style = Style::new().fg(color).add_modifier(Modifier::BOLD);
    (block, bar, style)
}

/// Draw the meter panel: CPU meters (aggregate + cores), memory gauge, and a
/// system info line. `agg_pct`/`core_pcts` are the CPU percentages between the
/// two most recent samples; they stay at zero until the second sample.
#[allow(clippy::too_many_arguments)]
pub fn draw_meters(
    f: &mut Frame,
    area: Rect,
    hist: &CpuHistory,
    agg_pct: f64,
    core_pcts: &[f64],
    mem: &MemInfo,
    load: &LoadAvg,
    uptime_secs: u64,
    nproc: usize,
) {
    let used_kb = mem.total_kb.saturating_sub(mem.available_kb);
    let mem_pct = if mem.total_kb > 0 {
        (100.0 * used_kb as f64 / mem.total_kb as f64).round().min(100.0) as u16
    } else {
        0
    };

    // Two rows: meters on top, info bar below.
    let rows = Layout::vertical([Constraint::Min(3), Constraint::Length(3)]).split(area);

    // --- meters row -------------------------------------------------------
    // Aggregate meter first, then up to 8 core meters, then the CPU sparkline.
    let n_meters = 1 + core_pcts.len().min(8);
    let mut constraints: Vec<Constraint> = vec![Constraint::Min(14); n_meters];
    constraints.push(Constraint::Min(16)); // sparkline
    let meter_areas = Layout::horizontal(constraints).split(rows[0]);

    let (block, bar, style) = cpu_meter("Avg", agg_pct, cpu_color(agg_pct));
    f.render_widget(block, meter_areas[0]);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(bar, style))),
        inner_of(meter_areas[0]),
    );

    for (i, pct) in core_pcts.iter().enumerate().take(8) {
        let (block, bar, style) = cpu_meter(&format!("Cpu{}", i), *pct, cpu_color(*pct));
        let area = meter_areas[1 + i];
        f.render_widget(block, area);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(bar, style))),
            inner_of(area),
        );
    }

    // CPU sparkline (aggregate history).
    let spark_area = meter_areas[n_meters];
    let spark = Sparkline::default()
        .data(&hist.aggregate)
        .max(100)
        .block(
            panel_border(Line::from("Cpu history".to_string()))
                .title_style(Style::new().fg(Color::DarkGray)),
        )
        .style(Style::new().fg(Color::Cyan));
    f.render_widget(spark, spark_area);

    // --- info row: memory gauge + load/uptime/tasks -----------------------
    let info = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(rows[1]);

    let mem_gauge = Gauge::default()
        .block(
            panel_border(Line::from(format!(
                " Mem[{}] ",
                human_bytes(mem.total_kb * 1024)
            ))),
        )
        .gauge_style(
            Style::new()
                .fg(mem_color(mem_pct as f64))
                .bg(Color::DarkGray),
        )
        .label(format!(
            "{:.1}%  {}/{}",
            mem_pct as f64,
            human_bytes(used_kb * 1024),
            human_bytes(mem.total_kb * 1024)
        ))
        .percent(mem_pct.min(100));
    f.render_widget(mem_gauge, info[0]);

    let up_d = uptime_secs / 86400;
    let up_h = (uptime_secs % 86400) / 3600;
    let up_m = (uptime_secs % 3600) / 60;
    // Match the C original: "3d04h" once days are involved, "04h12m" below.
    let uptime_str = if up_d > 0 {
        format!("{up_d}d{up_h:02}h")
    } else {
        format!("{up_h:02}h{up_m:02}m")
    };
    let sys_info = Paragraph::new(Line::from(vec![
        Span::styled(" Load ", Style::new().fg(Color::DarkGray)),
        Span::styled(
            format!("{:.2} {:.2} {:.2}", load.l1, load.l5, load.l15),
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  Tasks ", Style::new().fg(Color::DarkGray)),
        Span::styled(
            format!("{nproc}"),
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  Uptime ", Style::new().fg(Color::DarkGray)),
        Span::styled(
            uptime_str,
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
    ]))
    .block(panel_border(Line::from(" System ".to_string())));
    f.render_widget(sys_info, info[1]);
}

/// The inner area of a bordered block (one cell of padding on each side).
fn inner_of(area: Rect) -> Rect {
    Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    )
}

// ---------------------------------------------------------------- process list

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Pid,
    Cpu,
    Mem,
    Time,
}

impl SortBy {
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Pid => "PID",
            SortBy::Cpu => "CPU%",
            SortBy::Mem => "MEM%",
            SortBy::Time => "TIME+",
        }
    }

    /// Cycle to the next sort column (used by the `f`/sort keys).
    pub fn next(self) -> Self {
        match self {
            SortBy::Pid => SortBy::Cpu,
            SortBy::Cpu => SortBy::Mem,
            SortBy::Mem => SortBy::Time,
            SortBy::Time => SortBy::Pid,
        }
    }
}

/// Columns of the process table, in display order. Matches the C original:
/// PID USER S CPU% MEM% TIME+ COMMAND — plus PRI, which htop shows too.
const HEADERS: [&str; 8] = ["PID", "USER", "PRI", "S", "MEM%", "CPU%", "TIME+", "COMMAND"];

/// Index of the column a sort mode highlights in the header.
fn sort_column(by: SortBy) -> usize {
    match by {
        SortBy::Pid => 0,
        SortBy::Cpu => 5,
        SortBy::Mem => 4,
        SortBy::Time => 6,
    }
}

/// Total CPU time as "m:ss.cc" (htop's TIME+ format, hundredths of a second).
/// `clock_hz` defaults to the system's USER_HZ when zero.
pub fn format_time(ticks: u64, clock_hz: u64) -> String {
    let hz = if clock_hz > 0 { clock_hz } else { sysconf_clk_tck() };
    let secs = ticks as f64 / hz as f64;
    let total_cs = (secs * 100.0).round() as u64;
    format!("{}:{:02}.{:02}", total_cs / 6000, (total_cs / 100) % 60, total_cs % 100)
}

fn sysconf_clk_tck() -> u64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64
}

/// Sort processes in place according to the current mode; ties keep PID order.
pub fn sort_processes(procs: &mut [Process], by: SortBy, reverse: bool) {
    let key = |p: &Process| -> (f64, u64, i32) {
        match by {
            SortBy::Pid => (p.pid as f64, 0, p.pid),
            SortBy::Cpu => (p.cpu_percent, p.total_ticks, p.pid),
            SortBy::Mem => (p.mem_percent, p.total_ticks, p.pid),
            SortBy::Time => (p.total_ticks as f64, p.total_ticks, p.pid),
        }
    };
    procs.sort_by(|a, b| {
        let ka = key(a);
        let kb = key(b);
        let o = ka
            .0
            .partial_cmp(&kb.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(ka.1.cmp(&kb.1))
            .then(ka.2.cmp(&kb.2));
        if reverse { o.reverse() } else { o }
    });
}

/// Filter helper: case-insensitive substring match on command or user.
pub fn matches_filter(p: &Process, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let f = filter.to_lowercase();
    p.command.to_lowercase().contains(&f) || p.user.to_lowercase().contains(&f)
}

/// Build the process table widget. The caller renders it with
/// `frame.render_stateful_widget` so the selection state is preserved.
pub fn process_table<'a>(
    processes: &'a [Process],
    sort_by: SortBy,
    reverse: bool,
    filter: &str,
) -> Table<'a> {
    let rows: Vec<Row> = processes
        .iter()
        .map(|p| {
            Row::new(vec![
                Cell::from(p.pid.to_string()),
                Cell::from(p.user.clone()),
                Cell::from(p.priority.to_string()),
                Cell::from(p.state.to_string()).style(Style::new().fg(state_color(p.state))),
                Cell::from(format!("{:5.1}", p.mem_percent)),
                Cell::from(format!("{:5.1}", p.cpu_percent))
                    .style(Style::new().fg(cpu_color(p.cpu_percent)).add_modifier(Modifier::BOLD)),
                Cell::from(format_time(p.total_ticks, 0)),
                Cell::from(p.command.clone()),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(7),  // PID
        Constraint::Length(10), // USER
        Constraint::Length(4),  // PRI
        Constraint::Length(2),  // S
        Constraint::Length(6),  // MEM%
        Constraint::Length(6),  // CPU%
        Constraint::Length(10), // TIME+
        Constraint::Min(10),    // COMMAND
    ];

    let mut header = Vec::new();
    for (i, h) in HEADERS.iter().enumerate() {
        let mut span = Span::raw(*h);
        if i == sort_column(sort_by) {
            let arrow = if reverse { " ↓" } else { " ↑" };
            span = Span::styled(
                format!("{h}{arrow}"),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            );
        }
        header.push(span);
    }

    let title = if filter.is_empty() {
        format!(" ProcessList  sorted by {} ", sort_by.label())
    } else {
        format!(" ProcessList  sorted by {}  filter: {filter} ", sort_by.label())
    };

    Table::new(rows, widths)
        .header(Row::new(header))
        .row_highlight_style(
            Style::new()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ")
        .block(panel_border(Line::from(title)))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc_table::Process;
    use ratatui::widgets::Widget;

    #[test]
    fn format_time_renders_htop_style() {
        // 100 Hz clock: 150 ticks = 1.5s = 0:01.50
        assert_eq!(format_time(150, 100), "0:01.50");
        // Zero ticks.
        assert_eq!(format_time(0, 100), "0:00.00");
        // Over an hour: 360_000 ticks = 3600s = 60:00.00.
        assert_eq!(format_time(360_000, 100), "60:00.00");
        // Rounding: 105 ticks = 1.05s = 0:01.05; 104.9 -> 0:01.05 after round?
        // 104 ticks = 1.04s -> rounds to 0:01.04.
        assert_eq!(format_time(104, 100), "0:01.04");
        // Zero clock_hz falls back to the system value without panicking.
        let _ = format_time(100, 0);
    }

    #[test]
    fn sort_column_points_at_the_right_header() {
        // TIME+ is column 6 (PID USER PRI S MEM% CPU% TIME+ COMMAND).
        assert_eq!(sort_column(SortBy::Time), 6);
        assert_eq!(sort_column(SortBy::Pid), 0);
        assert_eq!(sort_column(SortBy::Cpu), 5);
        assert_eq!(sort_column(SortBy::Mem), 4);
        assert_eq!(HEADERS.len(), 8);
    }

    #[test]
    fn table_has_one_cell_per_header() {
        let p = Process {
            pid: 1,
            ppid: 0,
            user: "root".into(),
            state: 'S',
            command: "init".into(),
            priority: 20,
            total_ticks: 100,
            vm_rss_kb: 1024,
            cpu_percent: 1.0,
            mem_percent: 0.1,
        };
        let procs = [p];
        let t = process_table(&procs, SortBy::Cpu, true, "");
        // Row cell count must match HEADERS length (compile-time-ish check via
        // rendering is overkill; instead render into a small buffer).
        let mut buf = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 120, 6));
        let area = *buf.area();
        t.render(area, &mut buf);
        // Header row should contain TIME+ and PRI.
        let header: String = (0..120)
            .map(|x| buf[(x, 1)].symbol().to_string())
            .collect();
        assert!(header.contains("TIME+"), "header missing TIME+: {header:?}");
        assert!(header.contains("PRI"), "header missing PRI: {header:?}");
    }
}
