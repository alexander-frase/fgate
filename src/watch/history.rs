//! Two more views beside the overview. The history: every run the history file holds, newest first, to scroll
//! through, narrowed to the failed ones or to a text in the checkout or the command. And the checkouts: one row for
//! each checkout that ran or waits for something in the last 24 hours, with what it does now, how many of its runs
//! failed, and how long it held slots and waited for them.

use std::time::Duration;

use super::input::Key;
use super::overview::{RecentColumns, recent_heading, recent_row, short_age};
use super::screen::*;
use super::{Snapshot, Target, View};
use crate::gate::{self, Class, Done};

/// How far back the checkouts view looks.
const WITHIN: u64 = 24 * 3600;
/// The widest checkout-name column.
const PLACE: usize = 24;

/// What one checkout did in the last 24 hours, and does now.
#[derive(Debug, PartialEq)]
pub(super) struct Checkout {
    pub(super) place: String,
    /// The slot it holds, and for how long.
    running: Option<(Class, Duration)>,
    /// Its place in a line, and for how long it has waited.
    waiting: Option<(Class, usize, Duration)>,
    runs: usize,
    failed: usize,
    /// How long its runs held slots, and waited for them, in all.
    ran: Duration,
    waited: Duration,
    /// Its newest run: when it ended, whether it went well, its command.
    last: Option<(u64, bool, String)>,
}

/// The checkouts that run or wait now, then the others by their newest run, from the history (newest first).
pub(super) fn checkouts(snap: &Snapshot, history: &[Done], now: u64) -> Vec<Checkout> {
    let mut all: Vec<Checkout> = Vec::new();
    fn of<'a>(all: &'a mut Vec<Checkout>, place: &str) -> &'a mut Checkout {
        let at = all
            .iter()
            .position(|c| c.place == place)
            .unwrap_or_else(|| {
                all.push(Checkout {
                    place: place.to_string(),
                    running: None,
                    waiting: None,
                    runs: 0,
                    failed: 0,
                    ran: Duration::ZERO,
                    waited: Duration::ZERO,
                    last: None,
                });
                all.len() - 1
            });
        &mut all[at]
    }
    for (class, holders) in &snap.slots {
        for e in holders.iter().flatten() {
            of(&mut all, &e.place)
                .running
                .get_or_insert((*class, e.age()));
        }
    }
    for (class, e) in &snap.waiting {
        let nth = snap
            .waiting
            .iter()
            .filter(|(c, _)| c == class)
            .position(|(_, w)| w.pid == e.pid && w.since == e.since)
            .map_or(1, |n| n + 1);
        of(&mut all, &e.place)
            .waiting
            .get_or_insert((*class, nth, e.age()));
    }
    for d in history
        .iter()
        .take_while(|d| now.saturating_sub(d.ended) <= WITHIN)
    {
        let c = of(&mut all, &d.place);
        c.runs += 1;
        c.failed += usize::from(d.code != 0);
        c.ran += d.ran;
        c.waited += d.waited;
        c.last
            .get_or_insert_with(|| (d.ended, d.code == 0, d.command.clone()));
    }
    // Stable: within each group, the order they were found in, which is the newest run first.
    all.sort_by_key(|c| match (&c.running, &c.waiting) {
        (Some(_), _) => 0,
        (None, Some(_)) => 1,
        (None, None) => 2,
    });
    all
}

impl View {
    /// The runs the history view lists, as places in `history`: all, or the failed ones, or those with the filter's
    /// text in their checkout or command (capitals count for nothing).
    pub(super) fn listed(&self, history: &[Done]) -> Vec<usize> {
        let filter = self.filtering.as_ref().unwrap_or(&self.filter);
        let filter = filter.to_lowercase();
        history
            .iter()
            .enumerate()
            .filter(|(_, d)| !self.failed_only || d.code != 0)
            .filter(|(_, d)| {
                filter.is_empty()
                    || d.place.to_lowercase().contains(&filter)
                    || d.command.to_lowercase().contains(&filter)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The history view's frame.
    pub(super) fn history_view(
        &mut self,
        snap: &Snapshot,
        tick: usize,
        cols: usize,
        rows: usize,
        history: &[Done],
    ) -> Frame {
        let mut f = Frame::new(cols, rows);
        self.header(&mut f, snap, tick, history);
        let a = Area::new(2, 3, cols - 4, rows.saturating_sub(6));
        let w = a.w - 4;
        let listed = self.listed(history);
        // Under the heading, as many as fit; it scrolls to the selected run, and by the wheel.
        let fit = a.h.saturating_sub(3).max(1);
        let chosen = match &self.selected {
            Some(Target::Run(id)) => listed.iter().position(|&i| self.run_ids[i] == *id),
            _ => None,
        };
        if let (Some(i), true) = (chosen, self.reveal) {
            if i < self.list_from {
                self.list_from = i;
            } else if i >= self.list_from + fit {
                self.list_from = i + 1 - fit;
            }
        }
        self.list_from = self.list_from.min(listed.len().saturating_sub(fit));
        let from = self.list_from;
        let shown = &listed[from..listed.len().min(from + fit)];
        let columns = RecentColumns::fit(shown.iter().map(|&i| &history[i]), w);
        let mut body = vec![(recent_heading(&columns, w), PANEL)];
        let mut marks = Vec::new();
        if shown.is_empty() {
            let none = if history.is_empty() {
                "nothing has run yet"
            } else {
                "no run is like that: Esc shows them all again"
            };
            body.push((vec![(ink(MUTED), none.to_string())], PANEL));
        }
        let now = gate::now();
        for (n, &i) in shown.iter().enumerate() {
            let d = &history[i];
            let target = Target::Run(self.run_ids[i]);
            let bg = if self.selected.as_ref() == Some(&target) {
                SELECT
            } else if d.code != 0 {
                blend(RED, PANEL, 0.12)
            } else if n % 2 == 1 {
                STRIPE
            } else {
                PANEL
            };
            body.push((recent_row(d, now, &columns, w), bg));
            marks.push((1 + n, 1, target));
        }
        let mut status = if listed.len() <= fit {
            format!("{} runs", listed.len())
        } else {
            format!("{}–{} of {}", from + 1, from + shown.len(), listed.len())
        };
        if listed.len() < history.len() {
            status += &format!(" ({} in all)", history.len());
        }
        let mut status = vec![(ink(MUTED), status)];
        if self.failed_only {
            status.push((ink(RED), " · failed only".to_string()));
        }
        let filter = self.filtering.as_ref().unwrap_or(&self.filter);
        if !filter.is_empty() {
            status.push((ink(AMBER), format!(" · with \"{filter}\"")));
        }
        f.panel(a, "history", &status, ACCENT, &body);
        self.mark(&mut f, a, &marks);
        self.list_area = Some(a);

        let typed = self.filtering.as_ref().map(|t| format!("filter: {t}▏"));
        let keys: &[(&str, Key, &str)] = if typed.is_some() {
            &[("Enter", Key::Enter, "keep"), ("Esc", Key::Esc, "drop")]
        } else {
            &[
                ("↑↓", Key::Down, "select"),
                ("Enter", Key::Enter, "open"),
                ("f", Key::Char('f'), "failed only"),
                ("/", Key::Char('/'), "filter"),
                ("?", Key::Char('?'), "keys"),
                ("q", Key::Char('q'), "close"),
            ]
        };
        self.footer(&mut f, &snap.config, keys, typed);
        f
    }

    /// A key in the history view that is its own. Says whether it was.
    pub(super) fn history_key(&mut self, key: Key) -> bool {
        if let Some(text) = &mut self.filtering {
            match key {
                Key::Char(c) => text.push(c),
                Key::Backspace => {
                    text.pop();
                }
                Key::Enter => self.filter = self.filtering.take().unwrap_or_default(),
                Key::Esc => self.filtering = None,
                _ => return true,
            }
            self.list_from = 0;
            return true;
        }
        match key {
            Key::Char('f') => self.failed_only = !self.failed_only,
            Key::Char('/') => self.filtering = Some(self.filter.clone()),
            // First the narrowing goes, then the selection.
            Key::Esc if self.failed_only || !self.filter.is_empty() => {
                self.failed_only = false;
                self.filter.clear();
            }
            _ => return false,
        }
        self.list_from = 0;
        self.reveal = true;
        true
    }

    /// The checkouts view's frame.
    pub(super) fn checkouts_view(
        &mut self,
        snap: &Snapshot,
        tick: usize,
        cols: usize,
        rows: usize,
        history: &[Done],
    ) -> Frame {
        let mut f = Frame::new(cols, rows);
        self.header(&mut f, snap, tick, history);
        let a = Area::new(2, 3, cols - 4, rows.saturating_sub(6));
        let w = a.w - 4;
        let now = gate::now();
        let all = checkouts(snap, history, now);
        let place = all
            .iter()
            .map(|c| width_of(&c.place))
            .max()
            .unwrap_or(0)
            .clamp(8, PLACE);
        let mut l = Line::new(w);
        l.push(
            ink(MUTED),
            &format!(
                "{:<place$}  {:<22}{:>5}{:>8}{:>10}{:>10}   LAST RUN",
                "CHECKOUT", "NOW", "RUNS", "FAILED", "IN SLOTS", "WAITED"
            ),
        );
        let mut body = vec![(l.done(), PANEL)];
        let mut marks = Vec::new();
        if all.is_empty() {
            let none = "no checkout has run anything in the last 24 hours";
            body.push((vec![(ink(MUTED), none.to_string())], PANEL));
        }
        for (n, c) in all.iter().enumerate() {
            let target = Target::Place(c.place.clone());
            let bg = if self.selected.as_ref() == Some(&target) {
                SELECT
            } else if n % 2 == 1 {
                STRIPE
            } else {
                PANEL
            };
            body.push((checkout_row(c, now, place, w), bg));
            marks.push((1 + n, 1, target));
        }
        let status = vec![(ink(MUTED), format!("{} in the last 24 h", all.len()))];
        f.panel(a, "checkouts", &status, ACCENT, &body);
        self.mark(&mut f, a, &marks);
        self.list_area = None;
        self.footer(
            &mut f,
            &snap.config,
            &[
                ("↑↓", Key::Down, "select"),
                ("Enter", Key::Enter, "its runs"),
                ("?", Key::Char('?'), "keys"),
                ("q", Key::Char('q'), "close"),
            ],
            None,
        );
        f
    }
}

/// One checkout: what it does now, its runs and how many failed, how long they held slots and waited in all, and
/// its newest run.
fn checkout_row(c: &Checkout, now: u64, place: usize, width: usize) -> Spans {
    let mut l = Line::new(width);
    l.push(bold(CYAN), &format!("{:<place$}  ", clip(&c.place, place)));
    let (ink_now, what) = match (&c.running, &c.waiting) {
        (Some((class, age)), _) => (
            ink(GREEN),
            format!("runs in {} {}", class.name(), gate::duration(*age)),
        ),
        (None, Some((class, nth, age))) => (
            ink(AMBER),
            format!("#{nth} in {} line {}", class.name(), gate::duration(*age)),
        ),
        (None, None) => (ink(MUTED), "—".to_string()),
    };
    l.push(ink_now, &format!("{:<22}", clip(&what, 21)));
    l.push(ink(TEXT), &format!("{:>5}", c.runs));
    if c.failed > 0 {
        l.push(bold(RED), &format!("{:>8}", c.failed));
    } else {
        l.push(ink(MUTED), &format!("{:>8}", "—"));
    }
    let time = |d: Duration| {
        if d.is_zero() {
            "—".to_string()
        } else {
            gate::duration(d)
        }
    };
    l.push(
        ink(MUTED),
        &format!("{:>10}{:>10}   ", time(c.ran), time(c.waited)),
    );
    if let Some((ended, well, command)) = &c.last {
        let ago = Duration::from_secs(now.saturating_sub(*ended));
        l.push(ink(MUTED), &format!("{:>4} ", short_age(ago)));
        if *well {
            l.push(ink(GREEN), "✓ ");
        } else {
            l.push(bold(RED), "✗ ");
        }
        l.push(ink(TEXT), &clip(command, width.saturating_sub(l.width)));
    }
    l.done()
}
