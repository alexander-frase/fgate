//! The overview: a panel for each kind of slot with its jobs, the line, the machine's memory and CPU, the stats and
//! the limits, and the runs that ended last.

use std::time::Duration;

use super::input::Key;
use super::screen::*;
use super::stats::{Stats, busy, stats_row, stats_rows};
use super::{HISTORY, Snapshot, TABS, Target, View};
use crate::config::Config;
use crate::gate::{self, Class, Done, Entry};
use crate::progress::{self, Progress};
use crate::sys as job;

/// Rows of a panel that stand for something that can be selected: the first row, how many, and what.
pub(super) type Mark = (usize, usize, Target);

/// The widest checkout-name column.
const PLACE: usize = 20;
/// From this many columns, the machine, the line and the limits go into a sidebar.
const WIDE: usize = 122;
/// The sidebar's width at `WIDE` columns; wider, it takes a quarter of the extra room, up to `SIDEBAR_MAX`.
const SIDEBAR: usize = 38;
const SIDEBAR_MAX: usize = 54;
/// The command column of the recent runs keeps at least this much room; other columns go first.
const COMMAND_ROOM: usize = 40;
/// How far back the header counts failed runs.
const FAILED_WITHIN: u64 = 600;
/// How far back the stats look.
const STATS_WITHIN: u64 = 24 * 3600;
/// The rows of the recent runs' panel (a heading, three runs, its border) that the jobs' output lines leave free.
const RECENT_ROOM: usize = 6;
/// The rows of a running job without its output: who, the command, what it uses.
const JOB_ROWS: usize = 3;
/// From this many columns the header names every view; in fewer, only the one on show.
const ROOMY: usize = 150;
/// A job that has written nothing for this long is marked as quiet.
const QUIET: Duration = Duration::from_secs(60);
/// The usual time of a command is taken from this many of its newest runs, and said only from `USUAL_MIN` on;
/// a job that has run `LATE` times as long is marked.
const USUAL_FROM: usize = 9;
const USUAL_MIN: Duration = Duration::from_secs(10);
const LATE: f64 = 1.5;
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

impl View {
    /// The first rows: the gate at a glance on the left, the limits in force and the clock on the right.
    pub(super) fn header(&self, f: &mut Frame, snap: &Snapshot, tick: usize, history: &[Done]) {
        let config = &snap.config;
        let running = snap.running();
        let now = gate::now();
        let failed = history
            .iter()
            .take_while(|d| now.saturating_sub(d.ended) <= FAILED_WITHIN)
            .filter(|d| d.code != 0)
            .count();
        let margin = 2;
        let inner = f.w - 2 * margin;
        let pulse = if running > 0 && tick % 4 < 2 {
            ACCENT
        } else {
            MUTED
        };
        let (h, m, s) = job::local_time();
        let mode = if config.night {
            (
                NIGHT,
                format!("● night limits until {}:00", config.night_until),
            )
        } else {
            (AMBER, "● day limits".to_string())
        };
        let clock = format!("{h:02}:{m:02}:{s:02}");
        // The left side is cut where the limits and the clock begin.
        let right = width_of(&mode.1) + 3 + width_of(&clock);
        let mut l = Line::new(inner.saturating_sub(right + 2));
        l.push(ink(pulse), "◆ ");
        l.push(bold(ACCENT), "fgate");
        l.push(ink(TEXT), "   ");
        // The views, each under its key; where there is little room, only the one on show by its name.
        if self.interactive {
            for (key, name, tab) in TABS {
                let from = l.width;
                if tab == self.tab {
                    l.push(chip(Some(ACCENT)), &format!(" {key} {name} "));
                } else if inner >= ROOMY {
                    l.push(chip(None), &format!(" {key} "));
                    l.push(ink(MUTED), &format!(" {name}"));
                } else {
                    l.push(chip(None), &format!(" {key} "));
                }
                f.hit(
                    Area::new(margin + from, 1, l.width - from, 1),
                    Target::Key(Key::Char(key)),
                );
                l.push(ink(TEXT), "  ");
            }
            l.push(ink(TEXT), " ");
        }
        for (ink, text) in summary(running, snap.waiting.len(), snap.free, snap.low, failed) {
            l.push(ink, &text);
        }
        l.max = inner;
        l.right_many(&[
            (ink(mode.0), &mode.1),
            (ink(MUTED), "   "),
            (ink(TEXT), &clock),
        ]);
        f.spans(margin, 1, inner, &l.done());
    }

    /// The overview's frame, from what the gate holds now and the history (newest first).
    pub(super) fn overview(
        &mut self,
        snap: &Snapshot,
        tick: usize,
        cols: usize,
        rows: usize,
        history: &[Done],
    ) -> Frame {
        let config = &snap.config;
        let mut f = Frame::new(cols, rows);
        let now = gate::now();
        let stats = Stats::of(history, now.saturating_sub(STATS_WITHIN));
        let margin = 2;
        let inner = cols - 2 * margin;

        self.header(&mut f, snap, tick, history);

        // x shows while something that can be ended is selected.
        let mut keys = vec![("↑↓", Key::Down, "select"), ("Enter", Key::Enter, "open")];
        if matches!(
            self.selected,
            Some(Target::Job { .. } | Target::Waiter { .. })
        ) {
            keys.push(("x", Key::Char('x'), "end"));
        }
        keys.extend([
            ("?", Key::Char('?'), "keys"),
            ("q", Key::Char('q'), "close"),
        ]);
        self.footer(&mut f, config, &keys, None);

        // The body, between them.
        let top = 3;
        let height = rows.saturating_sub(top + 3);
        let bottom = top + height;
        let wide = cols >= WIDE;
        let left = if wide {
            let side_w = sidebar_width(cols);
            let w = inner - side_w - 2;
            let side = Area::new(margin + w + 2, top, side_w, height);
            self.sidebar(&mut f, snap, &stats, history, side);
            Area::new(margin, top, w, height)
        } else {
            let used =
                self.machine_across(&mut f, snap, &stats, Area::new(margin, top, inner, height));
            Area::new(
                margin,
                top + used + 1,
                inner,
                height.saturating_sub(used + 1),
            )
        };
        let w = left.w - 4;

        // How many of each running job's newest lines there is room for beside everything else.
        let has: Vec<usize> = snap
            .outputs
            .iter()
            .flatten()
            .flatten()
            .map(|k| k.newest(config.watch_lines).len())
            .collect();
        // A row more for each job whose output says how far it is.
        let mut others = RECENT_ROOM
            + snap
                .outputs
                .iter()
                .flatten()
                .flatten()
                .filter(|k| progress_row(&k.progress, w).is_some())
                .count();
        for (class, holders) in &snap.slots {
            let taken = holders.iter().filter(|h| h.is_some()).count();
            let sometimes = sometimes(*class);
            if taken > 0 || !sometimes {
                let free = usize::from(!sometimes && taken < holders.len());
                others += 2 + taken * JOB_ROWS + free;
            }
        }
        if !wide {
            others += 2 + snap.waiting.len();
        }
        let lines = lines_each(config.watch_lines, &has, left.h.saturating_sub(others));

        // A panel for each kind of slot (`now` and `solo` only while one runs); the line too when there is no
        // sidebar.
        let mut panels: Vec<(&str, Spans, Rows, Vec<Mark>)> = Vec::new();
        for ((class, holders), kept) in snap.slots.iter().zip(&snap.outputs) {
            let taken = holders.iter().filter(|h| h.is_some()).count();
            let sometimes = sometimes(*class);
            if sometimes && taken == 0 {
                continue;
            }
            let mut rows = Rows::new();
            let mut marks = Vec::new();
            let mut stripe = false;
            for (i, holder) in holders.iter().enumerate() {
                let Some(e) = holder else {
                    continue;
                };
                let newest = kept[i].as_ref().map_or(Vec::new(), |k| k.newest(lines));
                let said = Said {
                    usual: usual(history, e),
                    progress: kept[i].as_ref().map(|k| &k.progress),
                    quiet: kept[i].as_ref().map_or(Duration::ZERO, |k| k.quiet),
                    ending: self.ending(e),
                };
                let ceiling = snap.ceiling(*class);
                let share = self.job_share(e);
                let target = Target::job(*class, i, e);
                let bg = if self.selected.as_ref() == Some(&target) {
                    SELECT
                } else if stripe {
                    STRIPE
                } else {
                    PANEL
                };
                stripe = !stripe;
                let first = rows.len();
                for row in holder_rows(e, i, tick, ceiling, share, &newest, &said, w) {
                    rows.push((row, bg));
                }
                marks.push((first, rows.len() - first, target));
            }
            if !sometimes {
                if let Some(row) = free_row(holders, w) {
                    rows.push((row, PANEL));
                }
            }
            let mut status = vec![(
                ink(if taken > 0 { TEXT } else { MUTED }),
                format!("{taken}/{} busy", holders.len()),
            )];
            if *class == Class::Solo {
                status.push(if snap.handed_back {
                    (ink(MUTED), " · handed back, others run beside it".into())
                } else {
                    (
                        ink(AMBER),
                        " · alone on the machine, nothing else starts".into(),
                    )
                });
            }
            let waiters = snap.waiting.iter().filter(|(c, _)| c == class).count();
            if waiters > 0 {
                status.push((ink(AMBER), format!(" · {waiters} waiting")));
            }
            panels.push((class.name(), status, rows, marks));
        }
        if !wide {
            let mut queue = Rows::new();
            let mut marks = Vec::new();
            for (n, (class, e)) in snap.waiting.iter().enumerate() {
                let target = Target::waiter(e);
                let bg = if self.selected.as_ref() == Some(&target) {
                    SELECT
                } else {
                    PANEL
                };
                queue.push((waiting_row(n, *class, e, w), bg));
                marks.push((n, 1, target));
            }
            panels.push(("line", line_status(snap), queue, marks));
        }

        // One gap row between panels when there is room to spare for the recent runs.
        let wanted: usize = panels.iter().map(|(_, _, r, _)| r.len() + 2).sum();
        let gap = usize::from(wanted + panels.len() + 6 <= left.h);
        let mut y = left.y;
        for (title, status, rows, marks) in &panels {
            let room = bottom.saturating_sub(y);
            if room < 2 {
                break;
            }
            let h = (rows.len() + 2).min(room);
            let area = Area::new(left.x, y, left.w, h);
            f.panel(area, title, status, ACCENT, rows);
            self.mark(&mut f, area, marks);
            y += h + gap;
        }

        // What ran last, as much as fits; it scrolls to the selected run, and by the wheel.
        self.recent_area = None;
        let room = bottom.saturating_sub(y);
        if room >= 4 {
            let fit = room - 3;
            let chosen = match &self.selected {
                Some(Target::Run(id)) => self.run_ids.iter().position(|i| i == id),
                _ => None,
            };
            if let (Some(i), true) = (chosen, self.reveal) {
                if i < self.recent_from {
                    self.recent_from = i;
                } else if i >= self.recent_from + fit {
                    self.recent_from = i + 1 - fit;
                }
            }
            self.recent_from = self.recent_from.min(history.len().saturating_sub(fit));
            let from = self.recent_from;
            let done = &history[from..history.len().min(from + fit)];
            let cols = RecentColumns::fit(done, w);
            let mut rows = vec![(recent_heading(&cols, w), PANEL)];
            let mut marks = Vec::new();
            if done.is_empty() {
                rows.push((vec![(ink(MUTED), "nothing yet".to_string())], PANEL));
            }
            for (i, d) in done.iter().enumerate() {
                let target = Target::Run(self.run_ids[from + i]);
                let bg = if self.selected.as_ref() == Some(&target) {
                    SELECT
                } else if d.code != 0 {
                    blend(RED, PANEL, 0.12)
                } else if i % 2 == 1 {
                    STRIPE
                } else {
                    PANEL
                };
                rows.push((recent_row(d, now, &cols, w), bg));
                marks.push((1 + i, 1, target));
            }
            let status = if from == 0 {
                format!("{} runs", done.len())
            } else {
                format!("{}–{} of {}", from + 1, from + done.len(), history.len())
            };
            let status = vec![(ink(MUTED), status)];
            let h = (rows.len() + 2).min(room);
            let area = Area::new(left.x, y, left.w, h);
            f.panel(area, "recent", &status, ACCENT, &rows);
            self.mark(&mut f, area, &marks);
            self.recent_area = Some(area);
        }
        f
    }

    /// The rows of a panel drawn in `a` that stand for something: a click there selects it, and the selected one
    /// gets a bar at its left edge.
    pub(super) fn mark(&self, f: &mut Frame, a: Area, marks: &[Mark]) {
        for (first, n, target) in marks {
            let shown = a.h.saturating_sub(2 + first).min(*n);
            if shown == 0 {
                continue;
            }
            let rows = Area::new(a.x + 1, a.y + 1 + first, a.w - 2, shown);
            if self.selected.as_ref() == Some(target) {
                for y in rows.y..rows.y + rows.h {
                    f.put(rows.x, y, '▌', ink(ACCENT));
                }
            }
            f.hit(rows, target.clone());
        }
    }

    /// The sidebar: the machine's memory and CPU with their history, the line, the stats, then the limits.
    fn sidebar(
        &mut self,
        f: &mut Frame,
        state: &Snapshot,
        stats: &Stats,
        history: &[Done],
        a: Area,
    ) {
        let config = &state.config;
        let w = a.w - 4;
        let bottom = a.y + a.h;
        let used = state.total.saturating_sub(state.free);
        let frac = used as f64 / state.total.max(1) as f64;
        let cpu = self.cpu.back().copied().unwrap_or(0.0);
        let mut rows = Vec::new();

        let mut l = Line::new(w);
        l.push(ink(MUTED), "memory");
        l.right(
            ink(TEXT),
            &format!("{} / {}", gate::size(used), gate::size(state.total)),
        );
        rows.push(l.done());
        let mut l = Line::new(w);
        l.meter(frac, w, MEMORY_LEVELS);
        rows.push(l.done());
        rows.extend(graph(&self.memory, w, MEMORY_LEVELS));
        let mut l = Line::new(w);
        l.push(
            ink(if state.low { RED } else { MUTED }),
            &format!("{} free", gate::size(state.free)),
        );
        l.right(ink(MUTED), &format!("last {}", span(w)));
        rows.push(l.done());
        rows.push(Spans::new());
        let mut l = Line::new(w);
        l.push(ink(MUTED), "cpu");
        l.right(ink(TEXT), &format!("{:.0}%", cpu * 100.0));
        rows.push(l.done());
        let mut l = Line::new(w);
        l.meter(cpu, w, CPU_LEVELS);
        rows.push(l.done());
        rows.extend(graph(&self.cpu, w, CPU_LEVELS));
        let mut l = Line::new(w);
        l.right(ink(MUTED), &format!("last {}", span(w)));
        rows.push(l.done());

        let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
        let status = vec![(ink(MUTED), format!("{threads} threads"))];
        let rows: Rows = rows.into_iter().map(|r| (r, PANEL)).collect();
        let h = (rows.len() + 2).min(a.h);
        f.panel(
            Area::new(a.x, a.y, a.w, h),
            "machine",
            &status,
            VIOLET,
            &rows,
        );
        let mut y = a.y + h + 1;

        // The line: each waiter's place, name and wait, then its command.
        let mut queue = Rows::new();
        if state.held {
            let mut l = Line::new(w);
            l.push(
                ink(RED),
                &format!("held: needs {} GB free", config.min_free_gb),
            );
            queue.push((l.done(), PANEL));
        }
        let mut marks = Vec::new();
        for (n, (class, e)) in state.waiting.iter().enumerate() {
            let target = Target::waiter(e);
            let bg = if self.selected.as_ref() == Some(&target) {
                SELECT
            } else if n % 2 == 1 {
                STRIPE
            } else {
                PANEL
            };
            let first = queue.len();
            for row in queue_rows(n, *class, e, w) {
                queue.push((row, bg));
            }
            marks.push((first, queue.len() - first, target));
        }
        if bottom.saturating_sub(y) >= 2 {
            let h = (queue.len() + 2).min(bottom - y);
            let area = Area::new(a.x, y, a.w, h);
            f.panel(area, "line", &line_status(state), VIOLET, &queue);
            self.mark(f, area, &marks);
            y += h + 1;
        }

        // The last 24 hours, as much as fits: the busy graph and the classes first.
        if bottom.saturating_sub(y) >= 4 {
            let now = gate::now();
            // The jobs running now count towards the graph's newest columns too.
            let running = state.slots.iter().flat_map(|(_, s)| s.iter().flatten());
            let spans = history
                .iter()
                .map(|d| (d.ended.saturating_sub(d.ran.as_secs()), d.ended))
                .chain(running.map(|e| (e.since, now)));
            let slots: usize = state
                .slots
                .iter()
                .filter(|(c, _)| matches!(c, Class::Build | Class::Gpu))
                .map(|(_, s)| s.len())
                .sum();
            let load = busy(spans, now, STATS_WITHIN, w, slots);
            let rows: Rows = stats_rows(stats, &load, slots, w)
                .into_iter()
                .map(|r| (r, PANEL))
                .collect();
            let h = (rows.len() + 2).min(bottom - y);
            let status = vec![(ink(MUTED), "last 24 h".to_string())];
            f.panel(Area::new(a.x, y, a.w, h), "stats", &status, VIOLET, &rows);
            y += h + 1;
        }

        // The limits, last: they rarely change.
        if bottom.saturating_sub(y) >= 3 {
            let rows: Rows = self
                .limits(config)
                .into_iter()
                .map(|(key, value)| {
                    let mut l = Line::new(w);
                    l.push(ink(MUTED), &format!("{key:<12}"));
                    l.push(ink(TEXT), &value);
                    (l.done(), PANEL)
                })
                .collect();
            let h = (rows.len() + 2).min(bottom - y);
            f.panel(Area::new(a.x, y, a.w, h), "limits", &[], VIOLET, &rows);
        }
    }

    /// The limits in force, as (what, value).
    fn limits(&mut self, config: &Config) -> Vec<(&'static str, String)> {
        let no_ceilings = self.no_ceilings.get_or_insert_with(job::ceilings).clone();
        let mut limits = Vec::new();
        match &no_ceilings {
            Some(why) => limits.push(("ceilings", format!("none ({why})"))),
            None => {
                limits.push(("per job", format!("{} GB memory", config.mem_gb)));
                let cpu = if config.cpu_percent > 0 && config.cpu_percent < 100 {
                    format!("≤ {}% of all threads", config.cpu_percent)
                } else {
                    "no ceiling".to_string()
                };
                limits.push(("cpu", cpu));
            }
        }
        limits.push(("compiler", format!("{} jobs per command", config.jobs)));
        limits.push((
            "second job",
            format!("waits below {} GB free", config.min_free_gb),
        ));
        limits.push((
            "night",
            format!("{}:00 until {}:00", config.night_from, config.night_until),
        ));
        limits
    }

    /// The machine across the top, for narrower terminals: memory and CPU with their history, the limits and the
    /// last 24 hours each on one row. Says how many rows it took.
    fn machine_across(&mut self, f: &mut Frame, state: &Snapshot, stats: &Stats, a: Area) -> usize {
        let config = &state.config;
        let w = a.w - 4;
        let used = state.total.saturating_sub(state.free);
        let frac = used as f64 / state.total.max(1) as f64;
        let cpu = self.cpu.back().copied().unwrap_or(0.0);
        let gauge = (w / 3).clamp(10, 36);
        let mut rows = Vec::new();

        let mut l = Line::new(w);
        l.push(ink(MUTED), "memory ");
        l.meter(frac, gauge, MEMORY_LEVELS);
        l.push(
            ink(TEXT),
            &format!("  {} / {}", gate::size(used), gate::size(state.total)),
        );
        l.push(
            ink(if state.low { RED } else { MUTED }),
            &format!("  {} free", gate::size(state.free)),
        );
        let spark = w.saturating_sub(l.width + 12).min(HISTORY);
        l.right_many(&[
            (ink(MUTED), &sparkline(&self.memory, spark)),
            (ink(MUTED), &format!("  {:>7}", span(spark))),
        ]);
        rows.push(l.done());

        let mut l = Line::new(w);
        l.push(ink(MUTED), "cpu    ");
        l.meter(cpu, gauge, CPU_LEVELS);
        l.push(ink(TEXT), &format!("  {:>3.0}%", cpu * 100.0));
        l.right_many(&[
            (ink(CYAN), &sparkline(&self.cpu, spark)),
            (ink(MUTED), &format!("  {:>7}", span(spark))),
        ]);
        rows.push(l.done());

        // The limits, short enough for one row.
        let no_ceilings = self.no_ceilings.get_or_insert_with(job::ceilings).clone();
        let mut limits = vec![match &no_ceilings {
            Some(why) => format!("no memory or CPU ceilings ({why})"),
            None => format!("{} GB per job", config.mem_gb),
        }];
        if no_ceilings.is_none() && config.cpu_percent > 0 && config.cpu_percent < 100 {
            limits.push(format!("CPU ≤ {}%", config.cpu_percent));
        }
        limits.push(format!("{} jobs", config.jobs));
        limits.push(format!(
            "a second job waits below {} GB free",
            config.min_free_gb
        ));
        let mut l = Line::new(w);
        l.push(ink(MUTED), &limits.join(" · "));
        rows.push(l.done());
        rows.push(stats_row(stats, w));

        let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
        let status = vec![(ink(MUTED), format!("{threads} threads"))];
        let rows: Rows = rows.into_iter().map(|r| (r, PANEL)).collect();
        let h = (rows.len() + 2).min(a.h);
        f.panel(
            Area::new(a.x, a.y, a.w, h),
            "machine",
            &status,
            VIOLET,
            &rows,
        );
        h
    }
}
/// The header's chips: how many run and wait, free memory, and recent failures (only when there are some).
pub(super) fn summary(
    running: usize,
    waiting: usize,
    free: u64,
    low: bool,
    failed: usize,
) -> Spans {
    let mut chips = vec![
        (format!("{running} running"), (running > 0).then_some(GREEN)),
        (format!("{waiting} waiting"), (waiting > 0).then_some(AMBER)),
        (format!("{} free", gate::size(free)), low.then_some(RED)),
    ];
    if failed > 0 {
        chips.push((
            format!("{failed} failed in {} min", FAILED_WITHIN / 60),
            Some(RED),
        ));
    }
    let mut spans = Spans::new();
    for (text, color) in chips {
        spans.push((chip(color), format!(" {text} ")));
        spans.push((ink(TEXT), " ".to_string()));
    }
    spans
}

/// The line panel's status: how many wait.
pub(super) fn line_status(state: &Snapshot) -> Spans {
    let config = &state.config;
    if state.waiting.is_empty() {
        return vec![(ink(MUTED), "nobody waiting".to_string())];
    }
    let mut status = vec![(ink(AMBER), format!("{} waiting", state.waiting.len()))];
    if state.held {
        status.push((
            ink(RED),
            format!(" · held for {} GB free", config.min_free_gb),
        ));
    }
    status
}

/// The free slots of a kind, on one row: `○ 0  ○ 1  free`.
pub(super) fn free_row(holders: &[Option<Entry>], width: usize) -> Option<Spans> {
    let free: Vec<usize> = holders
        .iter()
        .enumerate()
        .filter(|(_, h)| h.is_none())
        .map(|(i, _)| i)
        .collect();
    if free.is_empty() {
        return None;
    }
    let mut l = Line::new(width);
    for i in free {
        l.push(ink(GREEN), "○ ");
        l.push(ink(MUTED), &format!("{i}  "));
    }
    l.push(ink(MUTED), "free");
    Some(l.done())
}

/// Whether a kind of slot has a panel only while one of its slots is taken.
pub(super) fn sometimes(class: Class) -> bool {
    matches!(class, Class::Now | Class::Solo)
}

/// How many output lines each job shows: `want`, or fewer so that all jobs' lines fit in `room` rows, but at least
/// one unless none are wanted. `has` is how many each job has to show, at most `want`.
pub(super) fn lines_each(want: usize, has: &[usize], room: usize) -> usize {
    let most = has.iter().copied().max().unwrap_or(0).min(want);
    (1..=most)
        .rev()
        .find(|&n| has.iter().map(|&h| h.min(n)).sum::<usize>() <= room)
        .unwrap_or(want.min(1))
}

/// What a job card shows of its job beyond the holder itself.
#[derive(Default)]
pub(super) struct Said<'a> {
    /// How long earlier runs of the same command took, if any did.
    pub(super) usual: Option<Duration>,
    /// What its output said of how far it is.
    pub(super) progress: Option<&'a Progress>,
    /// For how long it has written nothing.
    pub(super) quiet: Duration,
    /// It was asked to end from here, and has not yet.
    pub(super) ending: bool,
}

/// How long the command of `e` usually takes: the median of its newest runs that went well, in the same checkout
/// if it ran there before, else in any. None for a command not seen before, and for one that is over at once.
pub(super) fn usual(history: &[Done], e: &Entry) -> Option<Duration> {
    let of = |same_place: bool| {
        let mut ran: Vec<Duration> = history
            .iter()
            .filter(|d| {
                d.code == 0 && d.command == e.command && (!same_place || d.place == e.place)
            })
            .take(USUAL_FROM)
            .map(|d| d.ran)
            .collect();
        ran.sort();
        ran.get(ran.len() / 2).copied()
    };
    of(true).or_else(|| of(false)).filter(|d| *d >= USUAL_MIN)
}

/// How a job's time compares to the usual, as pieces for a row: a bar that fills as it runs, amber once it is well
/// past the usual, and the usual time.
pub(super) fn against_usual(l: &mut Line, age: Duration, usual: Duration) {
    let frac = age.as_secs_f64() / usual.as_secs_f64().max(1.0);
    l.push(ink(MUTED), "  ");
    l.bar(frac, 10, if frac > LATE { AMBER } else { ACCENT });
    l.push(ink(MUTED), &format!(" of ~{}", gate::duration(usual)));
}

/// What became of the tests one cell of a drawing stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tests {
    Passed,
    Failed,
    Ignored,
    /// Not run yet.
    Ahead,
}

/// The tests of `p` in at most `cells` cells, in the order they ran: each cell stands for as many tests as the
/// others, and is `Failed` if one of its tests failed.
pub(super) fn test_cells(p: &Progress, cells: usize) -> Vec<Tests> {
    let all = p.expected() as usize;
    let (ran, marks) = (p.ran() as usize, p.marks.as_bytes());
    let cells = cells.min(all);
    (0..cells)
        .map(|c| {
            let (from, to) = (
                c * all / cells,
                ((c + 1) * all / cells).max(c * all / cells + 1),
            );
            let marked = &marks[from.min(marks.len())..to.min(marks.len())];
            if marked.contains(&b'F') {
                Tests::Failed
            } else if from >= ran {
                Tests::Ahead
            } else if !marked.is_empty() && marked.iter().all(|m| *m == b'i') {
                Tests::Ignored
            } else {
                Tests::Passed
            }
        })
        .collect()
}

/// The counts of a test run in words: `412 of 809`, then what failed and what was left out.
pub(super) fn push_test_counts(l: &mut Line, p: &Progress) {
    let (ran, all) = (p.ran(), p.expected());
    if ran < all {
        l.push(ink(TEXT), &format!("{ran} of {all}"));
    } else {
        l.push(ink(TEXT), &format!("{all} ran"));
    }
    if p.failed > 0 {
        l.push(ink(MUTED), " · ");
        l.push(bold(RED), &format!("{} failed", p.failed));
    }
    if p.ignored > 0 {
        l.push(ink(MUTED), &format!(" · {} ignored", p.ignored));
    }
}

/// What a build said beyond its steps: errors and warnings.
pub(super) fn push_complaints(l: &mut Line, p: &Progress) {
    if p.errors > 0 {
        l.push(ink(MUTED), " · ");
        l.push(bold(RED), &progress::many(p.errors, "error"));
    }
    if p.warnings > 0 {
        l.push(ink(MUTED), " · ");
        l.push(ink(AMBER), &progress::many(p.warnings, "warning"));
    }
}

/// How far a job is, as its output said, on one row: its tests as a bar with what failed in red, or the build's
/// steps, or the crate cargo compiles now. None when its output said nothing of the kind.
pub(super) fn progress_row(p: &Progress, width: usize) -> Option<Spans> {
    let mut l = Line::new(width);
    let cells = (width / 3).clamp(8, 40);
    if p.expected() > 0 {
        l.push(ink(MUTED), "  tests ");
        for cell in test_cells(p, cells) {
            let color = match cell {
                Tests::Passed => GREEN,
                Tests::Failed => RED,
                Tests::Ignored => AMBER,
                Tests::Ahead => TRACK,
            };
            l.push(ink(color), "━");
        }
        l.push(ink(MUTED), "  ");
        push_test_counts(&mut l, p);
        push_complaints(&mut l, p);
    } else if let Some((at, of)) = p.step {
        l.push(ink(MUTED), "  build ");
        l.bar(at as f64 / of.max(1) as f64, cells, CYAN);
        l.push(ink(TEXT), &format!("  {at} of {of}"));
        push_complaints(&mut l, p);
    } else if p.crates > 0 {
        l.push(ink(MUTED), "  compiling ");
        l.push(ink(CYAN), &p.newest);
        l.push(
            ink(MUTED),
            &format!(" · {}", progress::many(p.crates, "crate")),
        );
        push_complaints(&mut l, p);
    } else if p.errors + p.warnings > 0 {
        l.push(ink(MUTED), "  said");
        push_complaints(&mut l, p);
    } else {
        return None;
    }
    Some(l.done())
}

/// A slot's holder: who and how long (against how long its command usually takes, and whether it has gone
/// quiet), the command, what its job uses, how far its output says it is, and its newest lines of output when
/// kept. The figures sit next to the name; the command and the output lines take the width.
#[allow(clippy::too_many_arguments)]
pub(super) fn holder_rows(
    e: &Entry,
    index: usize,
    tick: usize,
    ceiling: u64,
    share: Option<f64>,
    newest: &[&str],
    said: &Said,
    width: usize,
) -> Vec<Spans> {
    let mut rows = Vec::new();
    let mut l = Line::new(width);
    l.push(ink(ACCENT), &format!("{} ", SPINNER[tick % SPINNER.len()]));
    l.push(ink(MUTED), &format!("slot {index}  "));
    l.push(bold(CYAN), &format!("{:<PLACE$} ", e.place));
    l.push(bold(TEXT), &gate::duration(e.age()));
    if let Some(usual) = said.usual {
        against_usual(&mut l, e.age(), usual);
    }
    if said.ending {
        l.push(bold(RED), "  ending…");
    } else if said.quiet >= QUIET {
        l.push(
            ink(AMBER),
            &format!("  quiet {}", gate::duration(said.quiet)),
        );
    }
    rows.push(l.done());

    let mut l = Line::new(width);
    l.push(
        ink(TEXT),
        &format!("  {}", clip(&e.command, width.saturating_sub(2))),
    );
    rows.push(l.done());

    rows.push(usage_row(e, ceiling, share, width));
    rows.extend(said.progress.and_then(|p| progress_row(p, width)));

    for (i, line) in newest.iter().enumerate() {
        let mut l = Line::new(width);
        l.push(ink(MUTED), if i == 0 { "  › " } else { "    " });
        l.push(ink(MUTED), &clip(line, width.saturating_sub(4)));
        rows.push(l.done());
    }
    rows
}

/// What a running job uses, on one row: its memory against its ceiling, the peak, its share of the CPU, and how
/// many processes it has.
pub(super) fn usage_row(e: &Entry, ceiling: u64, share: Option<f64>, width: usize) -> Spans {
    let mut l = Line::new(width);
    let Some(usage) = e.usage else {
        l.push(
            ink(MUTED),
            "  (memory and CPU show once this fgate is the new version)",
        );
        return l.done();
    };
    let now = if usage.memory > 0 {
        usage.memory
    } else {
        usage.peak
    };
    let frac = now as f64 / ceiling.max(1) as f64;
    l.push(ink(MUTED), "  mem ");
    l.meter(frac, (width / 4).clamp(8, 27), JOB_LEVELS);
    l.push(
        ink(TEXT),
        &format!("  {} of {}", gate::size(now), gate::size(ceiling)),
    );
    l.push(ink(MUTED), &format!("  peak {}", gate::size(usage.peak)));
    if let Some(share) = share {
        l.push(ink(MUTED), "  cpu ");
        l.push(
            ink(level(share, CPU_LEVELS)),
            &format!("{:.0}%", share * 100.0),
        );
    }
    l.push(ink(MUTED), &format!("  {} procs", usage.processes));
    l.done()
}

/// A place in line on one row (no sidebar): its number, class and checkout, how long it has waited, the command.
pub(super) fn waiting_row(n: usize, class: Class, e: &Entry, width: usize) -> Spans {
    let mut l = Line::new(width);
    l.push(ink(AMBER), &format!("{:>2} ", n + 1));
    l.push(ink(MUTED), &format!("{:<6}", class.name()));
    l.push(
        ink(CYAN),
        &format!("{:<PLACE$} ", clip(&e.place, PLACE - 1)),
    );
    l.push(ink(AMBER), &format!("{:>7}  ", gate::duration(e.age())));
    l.push(ink(TEXT), &clip(&e.command, width.saturating_sub(l.width)));
    l.done()
}

/// The sidebar's width for a terminal `cols` wide (at least `WIDE`): it grows by a quarter of the columns past
/// `WIDE`, so the jobs and recent runs keep most of the extra room.
pub(super) fn sidebar_width(cols: usize) -> usize {
    (SIDEBAR + cols.saturating_sub(WIDE) / 4).min(SIDEBAR_MAX)
}

/// A place in line in the sidebar, on two rows: number, class, checkout and wait, then the command.
pub(super) fn queue_rows(n: usize, class: Class, e: &Entry, width: usize) -> [Spans; 2] {
    let mut l = Line::new(width);
    l.push(ink(AMBER), &format!("{:>2} ", n + 1));
    l.push(ink(MUTED), &format!("{:<6}", class.name()));
    let wait = gate::duration(e.age());
    l.push(
        ink(CYAN),
        &clip(
            &e.place,
            width.saturating_sub(l.width + width_of(&wait) + 1),
        ),
    );
    l.right(ink(AMBER), &wait);
    let first = l.done();
    let mut l = Line::new(width);
    l.push(
        ink(MUTED),
        &format!("   {}", clip(&e.command, width.saturating_sub(3))),
    );
    [first, l.done()]
}

/// Which columns the recent runs show, and how wide, for the rows shown and the room there is: the checkout and
/// the result as wide as their longest, and the class, then the peak, left out before the command gets too
/// little room.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RecentColumns {
    class: bool,
    peak: bool,
    place: usize,
    /// 0: no row has a result to show, and the column is left out.
    note: usize,
}

impl RecentColumns {
    pub(super) fn fit<'a>(runs: impl IntoIterator<Item = &'a Done>, width: usize) -> RecentColumns {
        let runs: Vec<&Done> = runs.into_iter().collect();
        let place = runs
            .iter()
            .map(|d| width_of(&d.place))
            .max()
            .unwrap_or(0)
            .clamp(8, PLACE);
        let note = runs.iter().map(|d| width_of(&note(d).0)).max().unwrap_or(0);
        let mut cols = RecentColumns {
            class: true,
            peak: true,
            place,
            note: if note > 0 { note.max(6) } else { 0 },
        };
        if width.saturating_sub(cols.fixed()) < COMMAND_ROOM {
            cols.class = false;
        }
        if width.saturating_sub(cols.fixed()) < COMMAND_ROOM {
            cols.peak = false;
        }
        cols
    }

    /// The columns before the command.
    pub(super) fn fixed(&self) -> usize {
        5 + 2
            + if self.class { 6 } else { 0 }
            + self.place
            + 1
            + 6
            + if self.peak { 9 } else { 0 }
            + 2
            + if self.note > 0 { self.note + 2 } else { 0 }
    }
}

/// A run's result to show: that it was ended from `fgate watch`; when it failed, what failed if its output told
/// (`1 of 809 failed`, `2 errors`), else its exit code; how long it waited when that was long enough to say.
pub(super) fn note(d: &Done) -> (String, Rgb) {
    if d.summary.stopped {
        ("ended from watch".to_string(), AMBER)
    } else if d.code != 0 {
        let what = d.summary.trouble();
        (what.unwrap_or_else(|| format!("exit {}", d.code)), RED)
    } else if d.waited.as_secs() >= 1 {
        (format!("waited {}", gate::duration(d.waited)), MUTED)
    } else {
        (String::new(), MUTED)
    }
}

/// The recent runs' column names, over `recent_row`'s columns.
pub(super) fn recent_heading(cols: &RecentColumns, width: usize) -> Spans {
    let mut text = format!("{:>4}   ", "WHEN");
    if cols.class {
        text += &format!("{:<6}", "CLASS");
    }
    text += &format!("{:<w$} {:>6}", "CHECKOUT", "RAN", w = cols.place);
    if cols.peak {
        text += &format!("{:>9}", "PEAK");
    }
    text += "  ";
    if cols.note > 0 {
        text += &format!("{:<w$}  ", "RESULT", w = cols.note);
    }
    text += "COMMAND";
    let mut l = Line::new(width);
    l.push(ink(MUTED), &text);
    l.done()
}

/// A finished run: how long ago, how it ended, its class and checkout, run time and peak memory, the exit code or
/// the wait, then the command, which takes the rest of the width.
pub(super) fn recent_row(d: &Done, now: u64, cols: &RecentColumns, width: usize) -> Spans {
    let mut l = Line::new(width);
    let ago = Duration::from_secs(now.saturating_sub(d.ended));
    l.push(ink(MUTED), &format!("{:>4} ", short_age(ago)));
    if d.code == 0 {
        l.push(ink(GREEN), "✓ ");
    } else {
        l.push(bold(RED), "✗ ");
    }
    if cols.class {
        l.push(ink(MUTED), &format!("{:<6}", d.class));
    }
    l.push(
        ink(TEXT),
        &format!("{:<w$} ", clip(&d.place, cols.place), w = cols.place),
    );
    l.push(ink(MUTED), &format!("{:>6}", gate::duration(d.ran)));
    if cols.peak {
        let peak = if d.peak > 0 {
            gate::size(d.peak)
        } else {
            String::new()
        };
        l.push(ink(MUTED), &format!("{peak:>9}"));
    }
    l.push(ink(MUTED), "  ");
    if cols.note > 0 {
        let (text, color) = note(d);
        l.push(ink(color), &format!("{text:<w$}  ", w = cols.note));
    }
    l.push(ink(TEXT), &clip(&d.command, width.saturating_sub(l.width)));
    l.done()
}

/// `40s`, `12m`, `3h`, `2d`.
pub(super) fn short_age(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(code: i32, waited: u64, command: &str) -> Done {
        Done {
            ended: 1_000,
            class: "build".into(),
            place: "spaceport-stage7".into(),
            command: command.into(),
            ran: Duration::from_secs(68),
            waited: Duration::from_secs(waited),
            peak: 11 << 30,
            code,
            summary: Default::default(),
        }
    }

    const LONG: &str = "python -I C:/Users/alexander/.claude/jobs/2233184a/tmp/shots.py C:/Users/alexander/.claude/jobs/2233184a/out";

    #[test]
    fn recent_rows_sit_under_their_headings_and_fit() {
        let runs = [done(101, 0, LONG), done(0, 0, LONG), done(0, 156, LONG)];
        for width in [76, 106, 206] {
            let cols = RecentColumns::fit(&runs, width);
            let heading = shown(&recent_heading(&cols, width));
            let rows: Vec<String> = runs
                .iter()
                .map(|d| shown(&recent_row(d, 1_032, &cols, width)))
                .collect();
            for row in rows.iter().chain([&heading]) {
                assert!(width_of(row) <= width, "{width}: {row}");
                assert!(!row.contains("ago"), "{row}");
            }
            for row in &rows {
                assert_eq!(at(row, "python"), at(&heading, "COMMAND"), "{row}");
                assert_eq!(at(row, "spaceport"), at(&heading, "CHECKOUT"), "{row}");
            }
            assert_eq!(at(&rows[0], "exit 101"), at(&heading, "RESULT"));
            assert_eq!(at(&rows[2], "waited 2m36s"), at(&heading, "RESULT"));
        }
        let wide = RecentColumns::fit(&runs, 206);
        assert_eq!(
            wide,
            RecentColumns {
                class: true,
                peak: true,
                place: 16,
                note: 12
            }
        );
        let row = shown(&recent_row(&runs[1], 1_032, &wide, 206));
        assert!(
            row.starts_with(" 32s ✓ build spaceport-stage7  1m08s  11.0 GB  "),
            "{row}"
        );
        assert!(row.ends_with(LONG), "{row}");
        // Narrow: the class goes first, then the peak.
        let narrow = RecentColumns::fit(&runs, 76);
        assert!(!narrow.class && !narrow.peak, "{narrow:?}");
        let middle = RecentColumns::fit(&runs, 100);
        assert!(!middle.class && middle.peak, "{middle:?}");
    }

    #[test]
    fn the_sidebar_grows_with_the_terminal_up_to_a_limit() {
        assert_eq!(sidebar_width(WIDE), SIDEBAR);
        assert_eq!(sidebar_width(WIDE + 40), SIDEBAR + 10);
        assert_eq!(sidebar_width(400), SIDEBAR_MAX);
    }

    #[test]
    fn the_result_column_goes_when_no_run_has_one() {
        let runs = [done(0, 0, "cargo build")];
        let cols = RecentColumns::fit(&runs, 206);
        assert_eq!(cols.note, 0);
        assert!(!shown(&recent_heading(&cols, 206)).contains("RESULT"));
    }

    #[test]
    fn the_summary_shows_failures_only_when_there_are_some() {
        let text = |s: Spans| shown(&s);
        assert_eq!(
            text(summary(3, 0, 34 << 30, false, 0)),
            " 3 running   0 waiting   34.0 GB free  "
        );
        let busy = summary(2, 1, 3 << 30, true, 2);
        assert!(text(busy.clone()).contains(" 2 failed in 10 min "));
        // Waiting and low memory are tinted; nothing waiting is a plain chip.
        assert_eq!(busy[2].0.fg, AMBER);
        assert_eq!(busy[4].0.fg, RED);
        assert_eq!(summary(0, 0, 0, false, 0)[2].0, chip(None));
    }

    #[test]
    fn holder_rows_keep_the_figures_together_and_show_the_newest_lines() {
        let e = Entry {
            since: gate::now() - 61,
            pid: 1,
            place: "geothermal".into(),
            command: LONG.into(),
            usage: Some(crate::sys::Usage {
                memory: 401 << 20,
                peak: 2 << 30,
                cpu: 0,
                processes: 9,
            }),
            needs: None,
        };
        for width in [76, 106, 206] {
            let rows: Vec<String> = holder_rows(
                &e,
                0,
                0,
                16 << 30,
                Some(0.11),
                &["Compiling bevy_render v0.15.1", " Finished", "  Running x"],
                &Said::default(),
                width,
            )
            .iter()
            .map(shown)
            .collect();
            assert_eq!(rows.len(), JOB_ROWS + 3);
            for row in &rows {
                assert!(width_of(row) <= width, "{width}: {row}");
            }
            // The time stays next to the name, not at the far edge.
            assert!(
                rows[0].contains("geothermal           1m01s"),
                "{}",
                rows[0]
            );
            assert_eq!(rows[3], "  › Compiling bevy_render v0.15.1");
            assert_eq!(rows[4], "     Finished");
            assert_eq!(rows[5], "      Running x");
        }
        let wide = holder_rows(&e, 0, 0, 16 << 30, None, &[], &Said::default(), 206);
        assert_eq!(wide.len(), JOB_ROWS);
        assert_eq!(shown(&wide[1]), format!("  {LONG}"));
    }

    #[test]
    fn jobs_show_fewer_lines_when_the_terminal_is_short() {
        assert_eq!(lines_each(3, &[3, 3], 6), 3);
        assert_eq!(lines_each(3, &[3, 3], 5), 2);
        // A job with less to show leaves its room to the others.
        assert_eq!(lines_each(3, &[3, 1], 4), 3);
        // Never fewer than one, unless none are wanted.
        assert_eq!(lines_each(3, &[3, 3], 0), 1);
        assert_eq!(lines_each(0, &[0, 0], 9), 0);
        assert_eq!(lines_each(usize::MAX, &[200], 50), 50);
    }

    #[test]
    fn free_slots_share_one_row() {
        let holders = [None, Some(entry("x", 5)), None];
        assert_eq!(shown(&free_row(&holders, 40).unwrap()), "○ 0  ○ 2  free");
        assert!(free_row(&[Some(entry("x", 5))], 40).is_none());
    }

    fn entry(place: &str, age: u64) -> Entry {
        Entry {
            since: gate::now() - age,
            pid: 1,
            place: place.into(),
            command: LONG.into(),
            usage: None,
            needs: None,
        }
    }

    #[test]
    fn waiting_rows_fit() {
        let e = entry("a-checkout-with-a-very-long-name", 95);
        for width in [36, 76, 206] {
            let row = shown(&waiting_row(0, Class::Build, &e, width));
            assert!(width_of(&row) <= width, "{width}: {row}");
        }
        let row = shown(&waiting_row(0, Class::Build, &e, 206));
        assert!(
            row.starts_with(" 1 build a-checkout-with-a-…    1m35s  python"),
            "{row}"
        );
        let [first, second] = queue_rows(0, Class::Build, &e, 34);
        assert_eq!(shown(&first), " 1 build a-checkout-with-a-… 1m35s");
        assert_eq!(width_of(&shown(&second)), 34);
        assert!(shown(&second).starts_with("   python -I"));
    }

    fn progress_of(lines: &[&str]) -> Progress {
        let mut reader = progress::Reader::default();
        for line in lines {
            reader.line(line, 0);
        }
        reader.progress
    }

    #[test]
    fn a_job_card_draws_how_far_its_tests_or_its_build_are() {
        let mut lines = vec!["running 80 tests".to_string()];
        lines.extend((0..40).map(|i| {
            let end = if i == 10 { "FAILED" } else { "ok" };
            format!("test t{i} ... {end}")
        }));
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let p = progress_of(&lines);
        // 20 cells of four tests each: the third has the failed one, the second half is not run yet.
        let cells = test_cells(&p, 20);
        assert_eq!(cells.len(), 20);
        assert_eq!(
            cells[..4],
            [Tests::Passed, Tests::Passed, Tests::Failed, Tests::Passed]
        );
        assert_eq!(
            (cells[9], cells[10], cells[19]),
            (Tests::Passed, Tests::Ahead, Tests::Ahead)
        );
        // Never more cells than tests.
        assert_eq!(
            test_cells(&progress_of(&["running 3 tests", "test a ... ignored"]), 20).len(),
            3
        );
        assert_eq!(
            test_cells(&progress_of(&["running 2 tests", "test a ... ignored"]), 9),
            [Tests::Ignored, Tests::Ahead]
        );
        assert!(test_cells(&Progress::default(), 20).is_empty());

        let row = progress_row(&p, 90).unwrap();
        assert_eq!(
            shown(&row),
            format!("  tests {}  40 of 80 · 1 failed", "━".repeat(30))
        );
        let red: Vec<&str> = row
            .iter()
            .filter(|(i, _)| i.fg == RED)
            .map(|(_, t)| t.as_str())
            .collect();
        assert_eq!(red, ["━", "1 failed"]);

        let p = progress_of(&[
            "   Compiling a v1",
            "warning: unused",
            "   Compiling foundry_app v0.1.0 (E:\\x)",
        ]);
        assert_eq!(
            shown(&progress_row(&p, 90).unwrap()),
            "  compiling foundry_app · 2 crates · 1 warning"
        );
        let p = progress_of(&["[12/48] Building a.o", "FAILED: a.o"]);
        assert_eq!(
            shown(&progress_row(&p, 48).unwrap()),
            format!("  build {}  12 of 48 · 1 error", "━".repeat(16))
        );
        assert_eq!(
            shown(&progress_row(&progress_of(&["error: no"]), 48).unwrap()),
            "  said · 1 error"
        );
        assert!(progress_row(&Progress::default(), 90).is_none());
    }

    #[test]
    fn the_usual_time_is_the_median_of_the_runs_that_went_well_here_first() {
        let run = |place: &str, command: &str, secs: u64, code: i32| Done {
            place: place.into(),
            command: command.into(),
            ran: Duration::from_secs(secs),
            code,
            ..done(0, 0, "")
        };
        let e = Entry {
            since: gate::now() - 100,
            pid: 1,
            place: "hub".into(),
            command: "cargo test".into(),
            usage: None,
            needs: None,
        };
        let history = [
            run("hub", "cargo test", 300, 0),
            run("hub", "cargo test", 20, 101),
            run("hub", "cargo build", 900, 0),
            run("rim", "cargo test", 50, 0),
            run("hub", "cargo test", 100, 0),
            run("hub", "cargo test", 200, 0),
        ];
        assert_eq!(usual(&history, &e), Some(Duration::from_secs(200)));
        // Not run here before: as it went elsewhere. Not run at all, or over at once: nothing to say.
        let elsewhere = Entry {
            place: "new".into(),
            ..e.clone()
        };
        assert_eq!(
            usual(&history[3..4], &elsewhere),
            Some(Duration::from_secs(50))
        );
        assert_eq!(usual(&history[1..3], &e), None);
        assert_eq!(usual(&[run("hub", "cargo test", 2, 0)], &e), None);

        // The card says so beside the time, and that the job has gone quiet.
        let said = Said {
            usual: Some(Duration::from_secs(200)),
            quiet: Duration::from_secs(130),
            ..Said::default()
        };
        let rows = holder_rows(&e, 0, 0, 16 << 30, None, &[], &said, 100);
        let first = shown(&rows[0]);
        assert!(
            first.contains(&format!("1m40s  {} of ~3m20s  quiet 2m10s", "━".repeat(10))),
            "{first}"
        );
        assert_eq!(
            rows[0]
                .iter()
                .filter(|(i, _)| i.fg == ACCENT)
                .map(|(_, t)| width_of(t))
                .max(),
            Some(5)
        );
        assert_eq!(rows.len(), JOB_ROWS);
        let p = progress_of(&["running 2 tests", "test a ... ok"]);
        let said = Said {
            progress: Some(&p),
            quiet: Duration::from_secs(59),
            ..Said::default()
        };
        let rows = holder_rows(&e, 0, 0, 16 << 30, None, &["test a ... ok"], &said, 100);
        assert_eq!(rows.len(), JOB_ROWS + 2);
        assert_eq!(shown(&rows[3]), "  tests ━━  1 of 2");
        assert!(!shown(&rows[0]).contains("quiet"));
    }

    #[test]
    fn a_failed_run_says_what_failed_where_its_output_told() {
        let mut d = done(101, 0, "cargo test");
        assert_eq!(note(&d), ("exit 101".to_string(), RED));
        d.summary = progress_of(&["running 809 tests", "test a ... FAILED", "test b ... ok"]);
        assert_eq!(note(&d), ("1 of 809 failed".to_string(), RED));
        d.summary = progress_of(&[
            "error[E0308]: mismatched types",
            "error: could not compile `a`",
        ]);
        assert_eq!(note(&d), ("1 error".to_string(), RED));
        // A run that went well says how long it waited, as before, whatever its output said.
        d.code = 0;
        d.waited = Duration::from_secs(65);
        assert_eq!(note(&d).0, "waited 1m05s");
    }
}
