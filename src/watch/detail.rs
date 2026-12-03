//! One job, waiter or finished run opened from the overview: its facts on top, and under them its output to scroll
//! through, the whole of it when its fgate keeps that (`output::Log`), else the last lines kept. A running job's
//! output is followed as it comes; when the job ends, the view goes on with the run it left.

use std::time::Duration;

use super::input::Key;
use super::overview::{
    Tests, against_usual, push_complaints, push_test_counts, test_cells, usage_row, usual,
};
use super::screen::*;
use super::{Snapshot, Target, View, run_id};
use crate::gate::{self, Class, Done, Entry};
use crate::output;
use crate::progress::{self, Kind, Progress};
use crate::switch;
use crate::sys as job;

/// The rows the command may take, wrapped.
const COMMAND_ROWS: usize = 3;
/// The most rows the tests take, drawn one by one, and how many failed tests are named.
const TEST_ROWS: usize = 3;
const FAILED_SHOWN: usize = 3;
/// From this many rows the tests are drawn on `TEST_ROWS` rows; in fewer, on one.
const ROOMY: usize = 30;
/// A job that has written nothing for this long is said to be quiet.
const QUIET: Duration = Duration::from_secs(60);
/// Rows above a line the view jumped to, so it is read in its place.
const LEAD: usize = 2;

/// What is on show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Subject {
    Job {
        class: Class,
        slot: usize,
        pid: u32,
        since: u64,
    },
    Waiter {
        pid: u32,
        since: u64,
    },
    Run(u64),
}

/// What a key in the opened view asks of the view around it.
#[derive(PartialEq, Eq, Debug)]
pub(super) enum Asks {
    Nothing,
    /// Back to the overview.
    Close,
    /// The job or run before or after this one.
    Step(isize),
    /// A message for the last row.
    Say(String),
}

pub(super) struct Detail {
    subject: Subject,
    /// Whose it is and what it runs, kept for the moment between a job's end and its run showing in the history.
    place: String,
    command: String,
    /// The job on show has ended, and left no run to go on with.
    ended: bool,
    /// The whole output's file, read on as it grows.
    log: Option<output::Log>,
    /// What the output said of how far the command is, or got.
    progress: Progress,
    /// The lines on show, and the number of the first of them, counted from the command's first.
    lines: Vec<String>,
    first: u64,
    kinds: Vec<Kind>,
    /// Lines still in progress (a progress bar drawn over and over), after the last complete one.
    partial: Vec<String>,
    /// The first line shown; `follow` keeps the end in view.
    top: usize,
    follow: bool,
    wrap: bool,
    /// The line the view jumped to last: an error, or a match of the search.
    current: Option<usize>,
    /// What is searched for, in lower case; and what is being typed after `/`.
    search: String,
    typing: Option<String>,
    /// How many rows the output had when it was drawn last, for paging.
    height: usize,
}

impl Detail {
    /// Opens what the selection points at, if it is still there.
    pub(super) fn open(
        target: &Target,
        snap: &Snapshot,
        history: &[Done],
        ids: &[u64],
    ) -> Option<Detail> {
        let (subject, place, command) = match target {
            Target::Job { class, slot, pid } => {
                let e = holder(snap, *class, *slot, *pid)?;
                let subject = Subject::Job {
                    class: *class,
                    slot: *slot,
                    pid: *pid,
                    since: e.since,
                };
                (subject, e.place.clone(), e.command.clone())
            }
            Target::Waiter { pid, since } => {
                let (_, e) = waiter(snap, *pid, *since)?;
                (
                    Subject::Waiter {
                        pid: *pid,
                        since: *since,
                    },
                    e.place.clone(),
                    e.command.clone(),
                )
            }
            Target::Run(id) => {
                let d = &history[ids.iter().position(|i| i == id)?];
                (Subject::Run(*id), d.place.clone(), d.command.clone())
            }
            Target::Place(_) | Target::Setting(_) | Target::Key(_) => return None,
        };
        let mut detail = Detail {
            subject,
            place,
            command,
            ended: false,
            log: None,
            progress: Progress::default(),
            lines: Vec::new(),
            first: 1,
            kinds: Vec::new(),
            partial: Vec::new(),
            top: 0,
            follow: true,
            wrap: false,
            current: None,
            search: String::new(),
            typing: None,
            height: 0,
        };
        if let Subject::Run(_) = subject {
            detail.load_run(snap);
        }
        detail.refresh(snap);
        Some(detail)
    }

    /// What the overview should have selected when this closes.
    pub(super) fn target(&self) -> Target {
        match self.subject {
            Subject::Job {
                class, slot, pid, ..
            } => Target::Job { class, slot, pid },
            Subject::Waiter { pid, since } => Target::Waiter { pid, since },
            Subject::Run(id) => Target::Run(id),
        }
    }

    /// A finished run's output: whole if it is kept whole, else its last lines.
    fn load_run(&mut self, snap: &Snapshot) {
        let Subject::Run(id) = self.subject else {
            return;
        };
        let Some(run) = output::runs(&snap.config)
            .into_iter()
            .find(|r| run_id(&r.done) == id)
        else {
            return;
        };
        self.take_run(run);
    }

    fn take_run(&mut self, run: output::Run) {
        self.lines.clear();
        self.kinds.clear();
        self.partial.clear();
        self.first = 1;
        self.progress = run.kept.progress.clone();
        self.log = output::Log::of_run(&run);
        if self.log.is_none() {
            self.first = run.kept.first() + 1;
            self.lines = run.kept.lines;
            self.lines.extend(run.kept.current);
        }
    }

    /// Looks again at what the gate holds: the output that came since, a waiter that got its slot, a job that ended.
    pub(super) fn refresh(&mut self, snap: &Snapshot) {
        match self.subject {
            Subject::Waiter { pid, since } => {
                // Its turn came: the same fgate holds a slot now.
                if waiter(snap, pid, since).is_none() {
                    let job = snap.slots.iter().find_map(|(class, holders)| {
                        let slot = holders
                            .iter()
                            .position(|h| h.as_ref().is_some_and(|e| e.pid == pid))?;
                        Some((*class, slot, holders[slot].as_ref()?.since))
                    });
                    match job {
                        Some((class, slot, since)) => {
                            self.subject = Subject::Job {
                                class,
                                slot,
                                pid,
                                since,
                            }
                        }
                        None => self.ended = true,
                    }
                }
            }
            Subject::Job {
                class,
                slot,
                pid,
                since,
            } if !self.ended => match holder(snap, class, slot, pid) {
                Some(e) => {
                    if self.log.is_none() {
                        self.log = output::Log::of_slot(&snap.config, class, slot, e);
                    }
                    let kept = snap.outputs[class_index(snap, class)][slot].as_ref();
                    self.partial = kept.map_or(Vec::new(), |k| k.current.clone());
                    if let Some(kept) = kept {
                        self.progress.clone_from(&kept.progress);
                    }
                    // Without the whole output, the last lines, as they are now.
                    if let (None, Some(kept)) = (&self.log, kept) {
                        self.first = kept.first() + 1;
                        self.lines.clone_from(&kept.lines);
                        self.kinds.clear();
                    }
                }
                None => {
                    // It ended: on with the run it left, if it kept its output.
                    let run = output::runs(&snap.config)
                        .into_iter()
                        .find(|r| r.kept.pid == pid && r.done.ended >= since);
                    match run {
                        Some(run) => {
                            self.subject = Subject::Run(run_id(&run.done));
                            self.take_run(run);
                        }
                        None => self.ended = true,
                    }
                }
            },
            // A finished run's output was found when it was opened, and grows no more.
            Subject::Run(_) | Subject::Job { .. } => {}
        }
        if let Some(log) = &mut self.log {
            if log.read() {
                self.lines.append(&mut log.lines);
            }
        }
        self.kinds.truncate(self.lines.len());
        for line in &self.lines[self.kinds.len()..] {
            self.kinds.push(progress::kind(line));
        }
    }

    /// Whether what is typed goes to the search.
    pub(super) fn typing(&self) -> bool {
        self.typing.is_some()
    }

    pub(super) fn key(&mut self, key: Key) -> Asks {
        if let Some(text) = &mut self.typing {
            match key {
                Key::Char(c) => text.push(c),
                Key::Backspace => {
                    text.pop();
                }
                Key::Esc => self.typing = None,
                Key::Enter => {
                    self.search = text.to_ascii_lowercase();
                    self.typing = None;
                    if !self.search.is_empty() {
                        self.current = None;
                        return self.find(true);
                    }
                }
                _ => {}
            }
            return Asks::Nothing;
        }
        let page = self.height.saturating_sub(1).max(1);
        match key {
            Key::Esc | Key::Backspace | Key::Char('q') => return Asks::Close,
            Key::Left => return Asks::Step(-1),
            Key::Right => return Asks::Step(1),
            Key::Up | Key::Char('k') => self.scroll(-1),
            Key::Down | Key::Char('j') => self.scroll(1),
            Key::PageUp => self.scroll(-(page as isize)),
            Key::PageDown | Key::Char(' ') => self.scroll(page as isize),
            Key::Home => self.scroll(isize::MIN),
            Key::End | Key::Char('f') => self.follow = true,
            Key::Char('w') => self.wrap = !self.wrap,
            Key::Char('/') => self.typing = Some(String::new()),
            Key::Char('n') | Key::Char('N') if self.search.is_empty() => {
                return Asks::Say("nothing is searched for yet: / starts a search".into());
            }
            Key::Char('n') => return self.find(true),
            Key::Char('N') => return self.find(false),
            Key::Char('e') => return self.trouble(true),
            Key::Char('E') => return self.trouble(false),
            _ => {}
        }
        Asks::Nothing
    }

    /// Scrolls by lines; the end is followed again once it is reached (`draw` sees to that).
    pub(super) fn scroll(&mut self, by: isize) {
        self.follow = false;
        self.top = self.top.saturating_add_signed(by);
    }

    /// Shows line `at`, a little below the top.
    fn jump(&mut self, at: usize) {
        self.current = Some(at);
        self.follow = false;
        self.top = at.saturating_sub(LEAD);
    }

    /// The line jumped to last, while it is still on show: the next jump goes on from it, else from the top.
    fn anchor(&self) -> Option<usize> {
        self.current
            .filter(|c| (self.top..self.top + self.height.max(1)).contains(c))
    }

    /// The first line from the one after the anchor on, or the last before it, for which `wanted` holds; past the
    /// end it goes on from the top, and past the top from the end, and says so.
    fn seek(&self, forward: bool, wanted: impl Fn(usize) -> bool) -> Option<(usize, bool)> {
        let all = self.lines.len();
        if forward {
            let from = self.anchor().map_or(self.top, |c| c + 1).min(all);
            let further = (from..all).find(|&i| wanted(i)).map(|i| (i, false));
            further.or_else(|| (0..from).find(|&i| wanted(i)).map(|i| (i, true)))
        } else {
            let before = self.anchor().unwrap_or(self.top).min(all);
            let further = (0..before).rev().find(|&i| wanted(i)).map(|i| (i, false));
            further.or_else(|| (before..all).rev().find(|&i| wanted(i)).map(|i| (i, true)))
        }
    }

    /// Goes to what `seek` found, or says that there is no `what`.
    fn go(&mut self, forward: bool, found: Option<(usize, bool)>, what: &str) -> Asks {
        match found {
            Some((at, around)) => {
                self.jump(at);
                match (around, forward) {
                    (false, _) => Asks::Nothing,
                    (true, true) => Asks::Say("past the end: on from the top".into()),
                    (true, false) => Asks::Say("past the top: on from the end".into()),
                }
            }
            None => Asks::Say(format!("this output has no {what}")),
        }
    }

    /// Jumps to the next or the last line with the searched text in it.
    fn find(&mut self, forward: bool) -> Asks {
        let found = self.seek(forward, |i| {
            self.lines[i].to_ascii_lowercase().contains(&self.search)
        });
        let what = format!("line with \"{}\" in it", self.search);
        self.go(forward, found, &what)
    }

    /// Jumps to the next or the last error or failed test.
    fn trouble(&mut self, forward: bool) -> Asks {
        let found = self.seek(forward, |i| self.kinds[i].is_trouble());
        self.go(forward, found, "error or failed test")
    }

    /// How many rows line `i` takes, `width` columns wide.
    fn rows_of(&self, i: usize, width: usize) -> usize {
        if !self.wrap {
            return 1;
        }
        let line = match self.lines.get(i) {
            Some(line) => line,
            None => &self.partial[i - self.lines.len()],
        };
        width_of(line).div_ceil(width.max(1)).max(1)
    }

    /// The first line to show so that the output's end fills `rows` rows, `width` columns wide.
    fn top_for_end(&self, width: usize, rows: usize) -> usize {
        let all = self.lines.len() + self.partial.len();
        let mut room = rows;
        let mut top = all;
        while top > 0 {
            let needs = self.rows_of(top - 1, width);
            if needs > room {
                break;
            }
            room -= needs;
            top -= 1;
        }
        top
    }

    /// Draws the opened view into `a`.
    pub(super) fn draw(
        &mut self,
        view: &View,
        f: &mut Frame,
        a: Area,
        snap: &Snapshot,
        history: &[Done],
        ids: &[u64],
    ) {
        let w = a.w.saturating_sub(4);
        let mut rows = Rows::new();
        for piece in wrapped(&self.command, w).into_iter().take(COMMAND_ROWS) {
            rows.push((vec![(bold(TEXT), piece)], PANEL));
        }
        // In a short terminal the tests take one row, so the output keeps most of them.
        let test_rows = if a.h >= ROOMY { TEST_ROWS } else { 1 };
        let (title, status) = match self.subject {
            Subject::Job {
                class, slot, pid, ..
            } => {
                let title = format!("{} · {} slot {slot}", self.place, class.name());
                match holder(snap, class, slot, pid) {
                    Some(e) => {
                        let mut l = Line::new(w);
                        l.push(ink(MUTED), "running for ");
                        l.push(ink(TEXT), &gate::duration(e.age()));
                        if let Some(usual) = usual(history, e) {
                            against_usual(&mut l, e.age(), usual);
                        }
                        let quiet = snap.outputs[class_index(snap, class)][slot]
                            .as_ref()
                            .map_or(Duration::ZERO, |k| k.quiet);
                        if view.ending(e) {
                            l.push(ink(MUTED), " · ");
                            l.push(bold(RED), "asked to end");
                        } else if quiet >= QUIET {
                            l.push(ink(MUTED), " · ");
                            l.push(
                                ink(AMBER),
                                &format!("has written nothing for {}", gate::duration(quiet)),
                            );
                        }
                        l.push(ink(MUTED), &format!(" · its fgate is process {pid}"));
                        rows.push((l.done(), PANEL));
                        rows.push((
                            usage_row(e, snap.ceiling(class), view.job_share(e), w),
                            PANEL,
                        ));
                        if let Some(row) = view.job_graphs(e, w) {
                            rows.push((row, PANEL));
                        }
                        for row in said_rows(&self.progress, e.age(), w, test_rows) {
                            rows.push((row, PANEL));
                        }
                        let age = format!("running {}", gate::duration(e.age()));
                        (title, vec![(ink(GREEN), age)])
                    }
                    None => (title, vec![(ink(MUTED), "ended".to_string())]),
                }
            }
            Subject::Waiter { pid, since } => match waiter(snap, pid, since) {
                Some((class, e)) => {
                    rows.push((waiter_facts(snap, class, e, w), PANEL));
                    let wait = format!("waiting {}", gate::duration(e.age()));
                    (
                        format!("{} · {} line", self.place, class.name()),
                        vec![(ink(AMBER), wait)],
                    )
                }
                None => (
                    self.place.clone(),
                    vec![(ink(MUTED), "left the line".to_string())],
                ),
            },
            Subject::Run(id) => match ids.iter().position(|i| *i == id).map(|i| &history[i]) {
                Some(d) => {
                    rows.push((run_facts(d, w), PANEL));
                    // Of a run whose output is no longer kept, the history still has the counts.
                    let said = if self.progress.is_empty() {
                        &d.summary
                    } else {
                        &self.progress
                    };
                    for row in said_rows(said, d.ran, w, test_rows) {
                        rows.push((row, PANEL));
                    }
                    let ago = Duration::from_secs(gate::now().saturating_sub(d.ended));
                    let status = if d.code == 0 {
                        (ink(GREEN), format!("✓ ended {} ago", long_ago(ago)))
                    } else {
                        (
                            bold(RED),
                            format!("✗ exit {} · {} ago", d.code, long_ago(ago)),
                        )
                    };
                    (format!("{} · {}", d.place, d.class), vec![status])
                }
                None => (self.place.clone(), vec![(ink(MUTED), "ended".to_string())]),
            },
        };

        // The output takes the rows that are left, under a rule that says what it is.
        let room = a.h.saturating_sub(2 + rows.len() + 1);
        let all = self.lines.len() + self.partial.len();
        let digits = (self.first + self.lines.len() as u64)
            .to_string()
            .len()
            .max(4);
        // The number, a gap that marks the line jumped to, the text, and the map of the whole at the right edge.
        let text_w = w.saturating_sub(digits + 2 + 2);
        let end = self.top_for_end(text_w, room);
        if self.follow || self.top >= end {
            self.top = end;
            self.follow = true;
        }
        self.height = room;
        rows.push((self.rule(w, all), PANEL));
        let map = self.map(room);
        let mut shown = 0;
        let mut i = self.top;
        if all == 0 {
            let mut l = Line::new(w);
            l.push(ink(MUTED), self.nothing());
            rows.push((l.done(), PANEL));
            shown = 1;
        }
        while shown < room && i < all {
            let (text, color, number) = match self.lines.get(i) {
                Some(line) => (line, tint(self.kinds[i]), Some(self.first + i as u64)),
                None => (&self.partial[i - self.lines.len()], MUTED, None),
            };
            let pieces = if self.wrap {
                wrapped(text, text_w)
            } else {
                vec![clip(text, text_w)]
            };
            for (n, piece) in pieces.iter().enumerate() {
                if shown == room {
                    break;
                }
                let mut l = Line::new(w);
                match number.filter(|_| n == 0) {
                    Some(number) => l.push(ink(TRACK), &format!("{number:>digits$}")),
                    None => l.push(
                        ink(TRACK),
                        &format!("{:>digits$}", if n == 0 { "…" } else { "" }),
                    ),
                }
                let here = self.current == Some(i) && n == 0;
                l.push(bold(ACCENT), if here { " ▸" } else { "  " });
                self.push_text(&mut l, piece, color);
                l.right(map[shown].0, map[shown].1);
                rows.push((l.done(), PANEL));
                shown += 1;
            }
            i += 1;
        }
        f.panel(a, &title, &status, ACCENT, &rows);
    }

    /// The rule above the output: how much of it there is, and whether its end is followed.
    fn rule(&self, w: usize, all: usize) -> Spans {
        let mut what = match (self.first, all) {
            (_, 0) => "output".to_string(),
            (1, _) => format!("output · {} lines", self.lines.len()),
            _ => format!(
                "output · the last {} of {} lines",
                self.lines.len(),
                self.first - 1 + self.lines.len() as u64
            ),
        };
        let running = matches!(self.subject, Subject::Job { .. }) && !self.ended;
        if self.follow && running {
            what += " · following the end";
        } else if self.top > 0 || !self.follow {
            // Not all of it fits: which lines are on show.
            let to = (self.top + self.height).min(self.lines.len());
            what += &format!(
                " · {}–{}",
                self.first + self.top as u64,
                self.first + to.saturating_sub(1) as u64
            );
        }
        if !self.search.is_empty() {
            what += &format!(" · searching \"{}\"", self.search);
        }
        if self.wrap {
            what += " · wrapped";
        }
        let mut l = Line::new(w);
        l.push(ink(TRACK), "── ");
        l.push(ink(MUTED), &what);
        l.push(ink(TRACK), " ");
        l.push(ink(TRACK), &"─".repeat(w.saturating_sub(l.width)));
        l.done()
    }

    /// Why there is no output to show.
    fn nothing(&self) -> &'static str {
        match self.subject {
            Subject::Waiter { .. } => "it has not started yet",
            Subject::Job { .. } if !self.ended => {
                "nothing yet, or its output is not kept: it goes to a terminal, capture = 0, or its fgate is older"
            }
            _ => {
                "its output is not kept: only the newest runs' is, and only output that went to a pipe or file"
            }
        }
    }

    /// The text of one row of output, the searched text set off in it.
    fn push_text(&self, l: &mut Line, text: &str, color: Rgb) {
        if self.search.is_empty() {
            l.push(ink(color), text);
            return;
        }
        // Lower case of ASCII only, so the places are the same in both.
        let lower = text.to_ascii_lowercase();
        let mut at = 0;
        while let Some(found) = lower[at..].find(&self.search) {
            let (from, to) = (at + found, at + found + self.search.len());
            l.push(ink(color), &text[at..from]);
            l.push(chip(Some(AMBER)), &text[from..to]);
            at = to;
        }
        l.push(ink(color), &text[at..]);
    }

    /// The whole output in `rows` cells, top to bottom: where errors and failed tests are (red), where warnings
    /// (amber), and which part is on show (lighter than the rest).
    fn map(&self, rows: usize) -> Vec<(Ink, &'static str)> {
        let all = self.lines.len();
        let mut map = vec![(ink(TRACK), "▐"); rows];
        if all == 0 || rows == 0 {
            return map;
        }
        // Each cell stands for the same number of lines, at least one.
        let per = all.div_ceil(rows).max(1);
        let to = self.top + self.height;
        for (r, cell) in map.iter_mut().enumerate() {
            let lines = (r * per).min(all)..((r + 1) * per).min(all);
            if lines.is_empty() {
                cell.1 = " ";
                continue;
            }
            let on_show = lines.start < to && lines.end > self.top;
            let kinds = &self.kinds[lines];
            cell.0 = if kinds.iter().any(|k| k.is_trouble()) {
                bold(RED)
            } else if kinds.contains(&Kind::Warning) {
                ink(AMBER)
            } else if on_show {
                ink(MUTED)
            } else {
                ink(TRACK)
            };
        }
        map
    }

    /// The keys of this view, for the last rows; while a search is typed, what is typed.
    pub(super) fn keys(&self) -> Vec<(&'static str, Key, &'static str)> {
        if self.typing.is_some() {
            return vec![("Enter", Key::Enter, "find"), ("Esc", Key::Esc, "leave it")];
        }
        let mut keys = vec![
            ("↑↓", Key::Down, "scroll"),
            ("f", Key::Char('f'), "follow"),
            ("e", Key::Char('e'), "next error"),
            ("/", Key::Char('/'), "search"),
        ];
        if !self.search.is_empty() {
            keys.push(("n", Key::Char('n'), "next match"));
        }
        if !self.ended && !matches!(self.subject, Subject::Run(_)) {
            keys.push(("x", Key::Char('x'), "end"));
        }
        keys.extend([
            ("w", Key::Char('w'), "wrap"),
            ("←→", Key::Right, "next"),
            ("Esc", Key::Esc, "back"),
        ]);
        keys
    }

    /// What is being typed after `/`, for the last row.
    pub(super) fn typed(&self) -> Option<String> {
        self.typing.as_ref().map(|t| format!("search: {t}▏"))
    }
}

/// What the output said of a build and of its tests, drawn: how long each took, the tests one by one in the order
/// they ended (or in groups, when there are more than fit on `test_rows` rows), and the first that failed by name.
/// `elapsed` is how long the command has run, or ran.
fn said_rows(p: &Progress, elapsed: Duration, w: usize, test_rows: usize) -> Vec<Spans> {
    let mut rows = Vec::new();
    let took = |from: u32, to: Option<u32>| {
        let to = to.map_or(elapsed.as_secs(), u64::from);
        gate::duration(Duration::from_secs(to.saturating_sub(from as u64)))
    };
    if p.crates > 0 || p.step.is_some() || p.errors + p.warnings > 0 {
        let mut l = Line::new(w);
        l.push(ink(MUTED), "build  ");
        if let Some(from) = p.compiling_from {
            l.push(ink(TEXT), &took(from, p.testing_from));
        }
        if let Some((at, of)) = p.step {
            l.push(ink(MUTED), &format!(" · step {at} of {of}"));
        }
        if p.crates > 0 {
            l.push(
                ink(MUTED),
                &format!(" · {}", progress::many(p.crates, "crate")),
            );
            if p.testing_from.is_none() {
                l.push(ink(MUTED), ", the newest ");
                l.push(ink(CYAN), &p.newest);
            }
        }
        push_complaints(&mut l, p);
        rows.push(l.done());
    }
    if p.expected() > 0 {
        let mut l = Line::new(w);
        l.push(ink(MUTED), "tests  ");
        if let Some(from) = p.testing_from {
            l.push(ink(TEXT), &took(from, None));
            l.push(ink(MUTED), " · ");
        }
        push_test_counts(&mut l, p);
        rows.push(l.done());
        let cells = test_cells(p, w.saturating_sub(7) * test_rows);
        for row in cells.chunks(w.saturating_sub(7).max(1)) {
            let mut l = Line::new(w);
            l.push(ink(MUTED), "       ");
            for cell in row {
                match cell {
                    Tests::Passed => l.push(ink(blend(GREEN, PANEL, 0.25)), "●"),
                    Tests::Failed => l.push(bold(RED), "✗"),
                    Tests::Ignored => l.push(ink(AMBER), "●"),
                    Tests::Ahead => l.push(ink(TRACK), "○"),
                }
            }
            rows.push(l.done());
        }
        for name in p.failed_names.iter().take(FAILED_SHOWN) {
            let mut l = Line::new(w);
            l.push(bold(RED), "     ✗ ");
            l.push(ink(TEXT), name);
            rows.push(l.done());
        }
        let more = (p.failed as usize).saturating_sub(FAILED_SHOWN.min(p.failed_names.len()));
        if more > 0 && !p.failed_names.is_empty() {
            let mut l = Line::new(w);
            l.push(
                ink(MUTED),
                &format!("       and {more} more: e goes from one to the next"),
            );
            rows.push(l.done());
        }
    }
    rows
}

/// The holder of a slot, if it is still the fgate `pid`.
fn holder(snap: &Snapshot, class: Class, slot: usize, pid: u32) -> Option<&Entry> {
    snap.slots[class_index(snap, class)]
        .1
        .get(slot)?
        .as_ref()
        .filter(|e| e.pid == pid)
}

fn class_index(snap: &Snapshot, class: Class) -> usize {
    snap.slots
        .iter()
        .position(|(c, _)| *c == class)
        .unwrap_or(0)
}

fn waiter(snap: &Snapshot, pid: u32, since: u64) -> Option<(Class, &Entry)> {
    snap.waiting
        .iter()
        .find(|(_, e)| e.pid == pid && e.since == since)
        .map(|(class, e)| (*class, e))
}

/// A waiter's place in its line, how long it has waited, and what it waits for beyond a slot.
fn waiter_facts(snap: &Snapshot, class: Class, e: &Entry, w: usize) -> Spans {
    let place = snap
        .waiting
        .iter()
        .filter(|(c, _)| *c == class)
        .position(|(_, other)| other.pid == e.pid && other.since == e.since)
        .map_or(0, |n| n + 1);
    let mut l = Line::new(w);
    l.push(ink(AMBER), &format!("#{place}"));
    l.push(
        ink(MUTED),
        &format!(" in the {} line · waiting for ", class.name()),
    );
    l.push(ink(TEXT), &gate::duration(e.age()));
    if let Some(lock) = &e.needs {
        l.push(
            ink(MUTED),
            &format!(
                " · builds into {}, one build at a time",
                switch::lock_name(std::path::Path::new(lock))
            ),
        );
    }
    if snap.held {
        l.push(
            ink(RED),
            &format!(" · held: needs {} GB free", snap.config.min_free_gb),
        );
    }
    l.done()
}

/// A finished run's facts on one row: when it ended, how long it ran and waited, its peak memory, how it ended.
fn run_facts(d: &Done, w: usize) -> Spans {
    let mut l = Line::new(w);
    l.push(ink(MUTED), "ended ");
    l.push(
        ink(TEXT),
        &clock_at(d.ended, gate::now(), job::local_time()),
    );
    l.push(ink(MUTED), " · ran ");
    l.push(ink(TEXT), &gate::duration(d.ran));
    if d.waited.as_secs() >= 1 {
        l.push(ink(MUTED), " · waited ");
        l.push(ink(TEXT), &gate::duration(d.waited));
    }
    if d.peak > 0 {
        l.push(ink(MUTED), " · peak memory ");
        l.push(ink(TEXT), &gate::size(d.peak));
    }
    l.push(ink(MUTED), " · ");
    if d.code == 0 {
        l.push(ink(GREEN), "exit 0");
    } else {
        l.push(bold(RED), &format!("exit {}", d.code));
    }
    l.done()
}

/// The local time of day at `then` (Unix seconds), from the clock now: `14:02`, `yesterday 14:02`, `3 days ago
/// 14:02`.
fn clock_at(then: u64, now: u64, (h, m, s): (u32, u32, u32)) -> String {
    let today = (h * 3600 + m * 60 + s) as u64;
    let ago = now.saturating_sub(then);
    let of_day = (today + 86400 - ago % 86400) % 86400;
    let clock = format!("{:02}:{:02}", of_day / 3600, of_day / 60 % 60);
    match if ago <= today {
        0
    } else {
        (ago - today).div_ceil(86400)
    } {
        0 => clock,
        1 => format!("yesterday {clock}"),
        days => format!("{days} days ago {clock}"),
    }
}

/// How long ago, also for days: `40s`, `3m05s`, `5h02m`, `2 days`.
fn long_ago(ago: Duration) -> String {
    match ago.as_secs() / 86400 {
        0 => gate::duration(ago),
        1 => "a day".to_string(),
        days => format!("{days} days"),
    }
}

/// The colour of a line of output, by what it is.
fn tint(kind: Kind) -> Rgb {
    match kind {
        Kind::Error | Kind::Failed => RED,
        Kind::Warning => AMBER,
        Kind::Passed => blend(GREEN, MUTED, 0.5),
        Kind::Ignored => MUTED,
        Kind::Step => CYAN,
        Kind::Other => TEXT,
    }
}

/// A text in pieces of at most `width` columns each, cut where they are full (a command or a line of output has
/// no better places).
pub(super) fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let cw = cell_width(c);
        if used + cw > width.max(1) {
            pieces.push(String::new());
            used = 0;
        }
        pieces.last_mut().expect("never empty").push(c);
        used += cw;
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_of_an_earlier_moment() {
        // Now it is 14:02:30.
        let now = 1_000_000;
        let at = |ago| clock_at(now - ago, now, (14, 2, 30));
        assert_eq!(at(0), "14:02");
        assert_eq!(at(150), "14:00");
        assert_eq!(at(14 * 3600 + 150), "00:00");
        assert_eq!(at(14 * 3600 + 151), "yesterday 23:59");
        assert_eq!(at(86400), "yesterday 14:02");
        assert_eq!(at(2 * 86400 - 3600), "2 days ago 15:02");
        assert_eq!(at(3 * 86400), "3 days ago 14:02");
        assert_eq!(long_ago(Duration::from_secs(185)), "3m05s");
        assert_eq!(long_ago(Duration::from_secs(30 * 3600)), "a day");
        assert_eq!(long_ago(Duration::from_secs(50 * 3600)), "2 days");
    }

    #[test]
    fn long_texts_wrap_where_they_are_full() {
        assert_eq!(wrapped("abcdefg", 3), ["abc", "def", "g"]);
        assert_eq!(wrapped("漢字漢", 5), ["漢字", "漢"]);
        assert_eq!(wrapped("", 5), [""]);
        assert_eq!(wrapped("ab", 0), ["a", "b"]);
    }

    #[test]
    fn the_tests_are_drawn_one_by_one_with_the_failed_ones_named() {
        let mut reader = progress::Reader::default();
        reader.line("   Compiling a v0.1.0 (E:/a)", 2);
        reader.line("warning: unused variable: `x`", 3);
        reader.line("running 12 tests", 40);
        for i in 0..8 {
            let end = ["ok", "FAILED", "ignored"][(i % 4).min(2) % 3];
            reader.line(&format!("test t{i} ... {end}"), 41);
        }
        let p = reader.progress;
        let rows: Vec<String> = said_rows(&p, Duration::from_secs(100), 60, 3)
            .iter()
            .map(shown)
            .collect();
        assert_eq!(
            rows,
            [
                "build  38s · 1 crate · 1 warning",
                "tests  1m00s · 8 of 12 · 2 failed · 4 ignored",
                "       ●✗●●●✗●●○○○○",
                "     ✗ t1",
                "     ✗ t5",
            ]
        );
        // More tests than fit are drawn in groups, on three rows at most; more failed than are named are counted.
        let mut reader = progress::Reader::default();
        reader.line("running 900 tests", 0);
        for i in 0..900 {
            reader.line(
                &format!("test t{i} ... {}", if i < 5 { "FAILED" } else { "ok" }),
                1,
            );
        }
        let rows = said_rows(&reader.progress, Duration::from_secs(9), 47, 3);
        let rows: Vec<String> = rows.iter().map(shown).collect();
        assert_eq!(rows.len(), 1 + 3 + 3 + 1);
        assert_eq!(rows[0], "tests  9s · 900 ran · 5 failed");
        assert_eq!(rows[1], format!("       ✗{}", "●".repeat(39)));
        assert_eq!(rows[3], format!("       {}", "●".repeat(40)));
        assert_eq!(rows[7], "       and 2 more: e goes from one to the next");
        let short = said_rows(&reader.progress, Duration::from_secs(9), 47, 1);
        assert_eq!(short.len(), 1 + 1 + 3 + 1);
        // A build alone, still at it; and output that said nothing takes no rows.
        let mut reader = progress::Reader::default();
        reader.line("   Compiling a v0.1.0 (E:/a)", 2);
        reader.line("   Compiling foundry_app v0.1.0 (E:/a)", 9);
        reader.line("error[E0308]: mismatched types", 9);
        let rows = said_rows(&reader.progress, Duration::from_secs(30), 80, 3);
        assert_eq!(
            shown(&rows[0]),
            "build  28s · 2 crates, the newest foundry_app · 1 error"
        );
        assert!(said_rows(&Progress::default(), Duration::ZERO, 80, 3).is_empty());
    }
}
