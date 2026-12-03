//! `fgate watch`: a live view of the gate in the terminal. Who holds each slot, what its job uses and its newest
//! lines of output (`watch_lines`), who waits, the machine's memory and CPU, and the last commands that ran. It only
//! reads what the gate keeps on disk, so it can be started and stopped at any time without touching anyone's place.
//!
//! The screen is drawn as panels on a dark background, under a header that sums up the gate in a few chips (how
//! many run and wait, free memory, recent failures). From `WIDE` columns the jobs and the recent runs fill a column
//! on the left, and the machine, the line and the limits sit in a sidebar on the right; narrower, the machine goes on
//! top and the line follows the jobs. Each frame is built whole as a grid of cells, and the rows that changed are
//! written over the last one's.
//!
//! The sidebar also sums up the last 24 hours from the history (`stats`): how many runs and how many failed, how
//! busy the slots were, each class's run times and waits, and the longest, heaviest and busiest; narrower, that is
//! one row under the machine.
//!
//! When its input is a terminal, the view takes keys and the mouse (`input`): the arrows or a click select a job, a
//! waiter or a finished run. What the gate holds is read four times a second (`Snapshot`), as before; a key draws
//! the view again at once from what was read last.

pub(crate) mod input;
mod overview;
mod screen;
mod stats;

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant, SystemTime};

use crate::config::Config;
use crate::gate::{self, CLASSES, Class, Done, Entry};
use crate::output;
use crate::sys::{self as job, QUIT};
use input::{Event, Key};
use screen::*;

/// How often the view reads what the gate holds, and draws again when nothing was pressed.
const FRAME: Duration = Duration::from_millis(250);
/// CPU and memory samples kept for the graphs (one a second): enough to fill a wide terminal.
const HISTORY: usize = 150;
/// This often the whole screen is written again, in case something else wrote on the terminal.
const WHOLE_EVERY: Duration = Duration::from_secs(5);
/// How long a message in the last row stays.
const FLASH: Duration = Duration::from_secs(5);
/// How far Page Up and Page Down move the selection.
const PAGE: isize = 10;
/// How far one turn of the wheel scrolls a list.
const WHEEL: usize = 3;

/// Own screen, no cursor, a window title; and back.
const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b]0;fgate watch\x07";
const LEAVE: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";

/// What a click or the selection can point at.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Target {
    /// A running job: its slot, and the fgate that holds it.
    Job { class: Class, slot: usize, pid: u32 },
    /// A place in line: the fgate that waits, and since when.
    Waiter { pid: u32, since: u64 },
    /// A finished run, by `run_id`.
    Run(u64),
    /// A key shown on the screen: a click presses it.
    Key(Key),
}

impl Target {
    fn job(class: Class, slot: usize, holder: &Entry) -> Target {
        Target::Job {
            class,
            slot,
            pid: holder.pid,
        }
    }

    fn waiter(waiter: &Entry) -> Target {
        Target::Waiter {
            pid: waiter.pid,
            since: waiter.since,
        }
    }
}

/// A number for a finished run, the same as long as the history holds it.
fn run_id(d: &Done) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (d.ended, &d.class, &d.place, &d.command).hash(&mut h);
    (d.ran, d.waited, d.peak, d.code).hash(&mut h);
    h.finish()
}

pub fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        None => live(),
        Some("--frame") => frame(&args[1..]),
        Some(other) => {
            eprintln!("fgate watch: unknown option {other}");
            ExitCode::from(2)
        }
    }
}

/// The view, until Ctrl+C, `q` or the terminal closing.
fn live() -> ExitCode {
    job::catch_quit();
    let terminal = job::Terminal::open();
    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "{ENTER}");
    // Should the view panic, its message belongs on the terminal's own screen, not on the one about to go.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut out = std::io::stdout();
        let _ = write!(out, "{LEAVE}");
        let _ = out.flush();
        hook(info);
    }));

    let mut view = View {
        interactive: terminal.is_some(),
        mouse: true,
        ..View::default()
    };
    let mut screen = Screen::default();
    let mut snap = Snapshot::read(Config::load());
    view.sample();
    view.load_history(&snap.config);
    let mut read = Instant::now();
    let mut whole = Instant::now();
    let mut tick = 0usize;
    while !QUIT.load(Ordering::SeqCst) && !view.quit {
        if read.elapsed() >= FRAME {
            snap = Snapshot::read(Config::load());
            view.sample();
            view.load_history(&snap.config);
            read = Instant::now();
            tick += 1;
            if whole.elapsed() >= WHOLE_EVERY {
                screen.forget();
                whole = Instant::now();
            }
        }
        let (cols, rows) = job::console_size();
        let frame = view.draw(&snap, tick, cols.max(40), rows.max(10));
        let out = screen.update(&frame);
        if !out.is_empty() {
            let _ = stdout.write_all(out.as_bytes());
            let _ = stdout.flush();
        }

        // Until the next reading, or a key or the mouse before that.
        let wait = FRAME.saturating_sub(read.elapsed());
        let Some(terminal) = &terminal else {
            std::thread::sleep(wait);
            continue;
        };
        let mouse = view.mouse;
        match terminal.events.recv_timeout(wait) {
            Ok(event) => {
                view.handle(event, &snap);
                while let Ok(event) = terminal.events.try_recv() {
                    view.handle(event, &snap);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
        }
        if view.mouse != mouse {
            terminal.mouse(view.mouse);
        }
    }
    drop(terminal);
    let _ = write!(stdout, "{LEAVE}");
    let _ = stdout.flush();
    ExitCode::SUCCESS
}

/// `fgate watch --frame [keys…]`: one frame as plain text, after these keys and clicks (`down`, `enter`, `q`,
/// `click:12,5`, `wheel:12,5,up`). The size is the terminal's, or `COLUMNS` × `LINES` when the text goes elsewhere.
/// For checking the view where nobody can look at it: tests, and scripts.
fn frame(keys: &[String]) -> ExitCode {
    let snap = Snapshot::read(Config::load());
    let mut view = View {
        interactive: true,
        mouse: true,
        ..View::default()
    };
    view.load_history(&snap.config);
    let (cols, rows) = job::console_size();
    let (cols, rows) = (cols.max(40), rows.max(10));
    for key in keys {
        let Some(event) = event_named(key) else {
            eprintln!("fgate watch --frame: unknown key {key}");
            return ExitCode::from(2);
        };
        // Drawn first: a click means what the frame before it showed there.
        view.draw(&snap, 0, cols, rows);
        view.handle(event, &snap);
    }
    print!("{}", view.draw(&snap, 0, cols, rows).text());
    ExitCode::SUCCESS
}

/// An event as `--frame` takes it: a key's name, `click:x,y` or `wheel:x,y,up`.
fn event_named(name: &str) -> Option<Event> {
    let at = |text: &str| {
        let mut n = text.split(',');
        let x = n.next()?.parse().ok()?;
        let y = n.next()?.parse().ok()?;
        Some((x, y, n.next().map(str::to_string)))
    };
    if let Some(rest) = name.strip_prefix("click:") {
        let (x, y, _) = at(rest)?;
        return Some(Event::Click { x, y });
    }
    if let Some(rest) = name.strip_prefix("wheel:") {
        let (x, y, way) = at(rest)?;
        let up = way.as_deref() != Some("down");
        return Some(Event::Wheel { x, y, up });
    }
    Key::named(name).map(Event::Key)
}

/// What the gate holds at one moment, read once for the frames until the next reading.
struct Snapshot {
    config: Config,
    slots: Vec<(Class, Vec<Option<Entry>>)>,
    /// What each slot's holder keeps of its output, slot by slot as `slots`.
    outputs: Vec<Vec<Option<output::Kept>>>,
    waiting: Vec<(Class, Entry)>,
    total: u64,
    free: u64,
    /// Less memory free than a second job needs.
    low: bool,
    /// Waiters are held for memory, not for a slot.
    held: bool,
    /// The solo run going now has handed the machine back.
    handed_back: bool,
}

impl Snapshot {
    fn read(config: Config) -> Snapshot {
        let slots: Vec<(Class, Vec<Option<Entry>>)> = CLASSES
            .iter()
            .map(|&c| (c, gate::slots(&config, c)))
            .collect();
        let waiting: Vec<(Class, Entry)> = CLASSES
            .iter()
            .flat_map(|&c| gate::line(&config, c).into_iter().map(move |e| (c, e)))
            .collect();
        let outputs = slots
            .iter()
            .map(|(class, holders)| {
                let kept = |(i, e): (usize, &Option<Entry>)| {
                    e.as_ref().and_then(|e| output::kept(&config, *class, i, e))
                };
                holders.iter().enumerate().map(kept).collect()
            })
            .collect();
        let (total, free) = job::memory();
        let low = free < config.min_free_gb as u64 * (1 << 30);
        let running = slots.iter().flat_map(|(_, s)| s.iter().flatten()).count();
        Snapshot {
            held: !waiting.is_empty() && low && (config.night || running > 0),
            handed_back: gate::handed_back(&config),
            slots,
            outputs,
            waiting,
            total,
            free,
            low,
            config,
        }
    }

    /// How many jobs run.
    fn running(&self) -> usize {
        self.slots
            .iter()
            .flat_map(|(_, s)| s.iter().flatten())
            .count()
    }

    /// The running jobs, then the waiters, in the order the overview shows them.
    fn live(&self) -> Vec<Target> {
        let jobs = self.slots.iter().flat_map(|(class, holders)| {
            holders
                .iter()
                .enumerate()
                .filter_map(|(i, h)| h.as_ref().map(|e| Target::job(*class, i, e)))
        });
        let waiters = self.waiting.iter().map(|(_, e)| Target::waiter(e));
        jobs.chain(waiters).collect()
    }
}

/// What the view remembers between frames: the CPU and memory history, each job's last CPU reading, the history,
/// and what the person at the terminal has selected and opened.
#[derive(Default)]
struct View {
    cpu: VecDeque<f64>,
    memory: VecDeque<f64>,
    last_cpu: Option<(u64, u64)>,
    last_sample: Option<Instant>,
    /// Per running job (slot file text's start): its CPU time and when it was read, and its share since.
    jobs: HashMap<(String, u64), (u64, Instant, f64)>,
    /// Why there are no memory and CPU ceilings on this system, if there aren't (asked once).
    no_ceilings: Option<Option<String>>,
    /// The whole history, newest first, read again only when the file changes, and each run's `run_id`.
    history: Vec<Done>,
    run_ids: Vec<u64>,
    history_stamp: Option<(SystemTime, u64)>,

    /// Keys and the mouse reach the view (its input is a terminal).
    interactive: bool,
    /// The view has the mouse; otherwise the terminal does, to select text with.
    mouse: bool,
    selected: Option<Target>,
    /// A key moved the selection: the lists scroll so that it shows.
    reveal: bool,
    /// The first of the recent runs shown, and where their panel was drawn last.
    recent_from: usize,
    recent_area: Option<Area>,
    /// The keys are on show.
    help: bool,
    /// What a click meant in the frame drawn last.
    hits: Vec<(Area, Target)>,
    /// A message for the last row, and since when it shows.
    flash: Option<(String, Instant)>,
    /// `q` was pressed.
    quit: bool,
}

impl View {
    /// Takes the machine's CPU and memory once a second.
    fn sample(&mut self) {
        if self
            .last_sample
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.last_sample = Some(Instant::now());
        let (busy, all) = job::cpu_times();
        if let Some((b0, a0)) = self.last_cpu {
            if all > a0 {
                push(&mut self.cpu, (busy - b0) as f64 / (all - a0) as f64);
            }
        }
        self.last_cpu = Some((busy, all));
        let (total, free) = job::memory();
        if total > 0 {
            push(&mut self.memory, 1.0 - free as f64 / total as f64);
        }
    }

    /// A running job's share of the whole machine's CPU, from how its CPU time grew.
    fn job_cpu(&mut self, key: (String, u64), cpu: u64) -> Option<f64> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let now = Instant::now();
        match self.jobs.get(&key).copied() {
            Some((c0, t0, share)) => {
                let secs = now.duration_since(t0).as_secs_f64();
                if secs < 1.5 {
                    // Not known yet (NaN) until a second reading.
                    return Some(share).filter(|s| !s.is_nan());
                }
                let share = (cpu.saturating_sub(c0) as f64 / 1e7 / secs / threads).clamp(0.0, 1.0);
                self.jobs.insert(key, (cpu, now, share));
                Some(share)
            }
            None => {
                self.jobs.insert(key, (cpu, now, f64::NAN));
                None
            }
        }
        .filter(|s| !s.is_nan())
    }

    /// Reads the history again if it changed since the last frame.
    fn load_history(&mut self, config: &Config) {
        let stamp = gate::history_stamp(config);
        if stamp.is_none() || stamp != self.history_stamp {
            self.set_history(gate::history(config, usize::MAX));
            self.history_stamp = stamp;
        }
    }

    fn set_history(&mut self, history: Vec<Done>) {
        self.run_ids = history.iter().map(run_id).collect();
        self.history = history;
    }

    fn draw(&mut self, snap: &Snapshot, tick: usize, cols: usize, rows: usize) -> Frame {
        // What is selected may be gone: a job that ended, a run the history no longer holds.
        let there = match &self.selected {
            None | Some(Target::Key(_)) => false,
            Some(Target::Run(id)) => self.run_ids.contains(id),
            Some(live) => snap.live().contains(live),
        };
        if !there {
            self.selected = None;
        }
        // Taken out for the frame, so the panels can borrow the view.
        let history = std::mem::take(&mut self.history);
        let mut f = self.overview(snap, tick, cols, rows, &history);
        self.history = history;
        if self.help {
            self.keys_box(&mut f);
        }
        self.reveal = false;
        self.hits = std::mem::take(&mut f.hits);
        f
    }

    /// What the person at the terminal did, against what the last frame showed.
    fn handle(&mut self, event: Event, snap: &Snapshot) {
        match event {
            Event::Key(key) => self.key(key, snap),
            Event::Click { x, y } => {
                if self.help {
                    self.help = false;
                    return;
                }
                let inside = |a: &Area| x >= a.x && x < a.x + a.w && y >= a.y && y < a.y + a.h;
                let target = self.hits.iter().rev().find(|(a, _)| inside(a));
                match target.map(|(_, t)| t.clone()) {
                    Some(Target::Key(key)) => self.key(key, snap),
                    Some(target) => self.selected = Some(target),
                    None => {}
                }
            }
            Event::Wheel { x, y, up } => {
                if self.help {
                    return;
                }
                let over_recent = self
                    .recent_area
                    .is_some_and(|a| x >= a.x && x < a.x + a.w && y >= a.y && y < a.y + a.h);
                if over_recent {
                    // The overview keeps it within what the history holds.
                    self.recent_from = if up {
                        self.recent_from.saturating_sub(WHEEL)
                    } else {
                        self.recent_from + WHEEL
                    };
                } else {
                    self.step(snap, if up { -1 } else { 1 });
                }
            }
            Event::Resize => {}
        }
    }

    fn key(&mut self, key: Key, snap: &Snapshot) {
        if self.help {
            // Any key puts the keys away; `q` still closes the view.
            self.help = false;
            self.quit = key == Key::Char('q');
            return;
        }
        match key {
            Key::Up | Key::Char('k') => self.step(snap, -1),
            Key::Down | Key::Char('j') => self.step(snap, 1),
            Key::PageUp => self.step(snap, -PAGE),
            Key::PageDown => self.step(snap, PAGE),
            Key::Home => self.step(snap, isize::MIN),
            Key::End => self.step(snap, isize::MAX),
            Key::Esc => self.selected = None,
            Key::Char('?') => self.help = true,
            Key::Char('m') => {
                self.mouse = !self.mouse;
                self.say(if self.mouse {
                    "the mouse selects jobs and runs again"
                } else {
                    "the mouse is the terminal's again, to select text with: m takes it back"
                });
            }
            Key::Char('q') => self.quit = true,
            _ => {}
        }
    }

    /// Moves the selection `by` places through the running jobs, the waiters and the finished runs; from nothing
    /// selected, to the first of them.
    fn step(&mut self, snap: &Snapshot, by: isize) {
        let live = snap.live();
        let all = live.len() + self.run_ids.len();
        if all == 0 {
            return;
        }
        let at = match &self.selected {
            Some(Target::Run(id)) => self
                .run_ids
                .iter()
                .position(|i| i == id)
                .map(|i| live.len() + i),
            Some(target) => live.iter().position(|t| t == target),
            None => None,
        };
        let to = match at {
            Some(at) => at.saturating_add_signed(by).min(all - 1),
            None if by == isize::MAX => all - 1,
            None => 0,
        };
        self.selected = Some(match live.get(to) {
            Some(target) => target.clone(),
            None => Target::Run(self.run_ids[to - live.len()]),
        });
        self.reveal = true;
    }

    /// Shows a message in the last row for a while.
    fn say(&mut self, text: &str) {
        self.flash = Some((text.to_string(), Instant::now()));
    }

    /// The last rows: the keys of what is on show, each a place to click, with the version; then the newest
    /// message, or where the settings are.
    fn footer(&mut self, f: &mut Frame, config: &Config, keys: &[(&str, Key, &str)]) {
        let margin = 2;
        let inner = f.w - 2 * margin;
        let y = f.h - 2;
        let mut l = Line::new(inner);
        let mut caps = Vec::new();
        if self.interactive {
            for (cap, key, what) in keys {
                let from = l.width;
                l.push(KEYCAP, &format!(" {cap} "));
                l.push(ink(MUTED), &format!(" {what}"));
                caps.push((from, l.width - from, *key));
                l.push(ink(MUTED), "    ");
            }
        } else {
            for (key, what) in [
                ("fgate peek <name>", "follow a job's output"),
                ("fgate status", "print it once"),
                ("Ctrl+C", "close"),
            ] {
                l.push(KEYCAP, &format!(" {key} "));
                l.push(ink(MUTED), &format!(" {what}    "));
            }
        }
        let version = format!("fgate {}", env!("CARGO_PKG_VERSION"));
        if l.width + width_of(&version) <= inner {
            l.right(ink(MUTED), &version);
        }
        f.spans(margin, y, inner, &l.done());
        for (x, w, key) in caps {
            if x + w <= inner {
                f.hit(Area::new(margin + x, y, w, 1), Target::Key(key));
            }
        }

        if self
            .flash
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= FLASH)
        {
            self.flash = None;
        }
        let last = match &self.flash {
            Some((text, _)) => (ink(AMBER), text.clone()),
            None => (ink(MUTED), format!("settings  {}", config.file().display())),
        };
        if width_of(&last.1) <= inner {
            f.spans(margin, f.h - 1, inner, &[last]);
        }
    }

    /// The keys, in a box over the middle of the frame.
    fn keys_box(&self, f: &mut Frame) {
        let keys = [
            (
                "↑ ↓  j k",
                "select a running job, a waiter or a finished run",
            ),
            (
                "PgUp PgDn",
                "ten at a time; Home and End, the first and the last",
            ),
            ("Esc", "select nothing"),
            (
                "m",
                "give the mouse back to the terminal, to select text; again takes it back",
            ),
            ("?", "these keys"),
            ("q  Ctrl+C", "close"),
        ];
        let mouse = [
            (
                "click",
                "select what is under the mouse, or press a key shown in the last rows",
            ),
            ("wheel", "scroll the recent runs, or move the selection"),
        ];
        let shell = [
            ("fgate peek <name>", "follow a job's output in a shell"),
            ("fgate status", "print the slots and the line once"),
        ];
        let w = (f.w.saturating_sub(8)).min(96);
        let inner = w.saturating_sub(4);
        let mut rows = Rows::new();
        for (i, group) in [&keys[..], &mouse[..], &shell[..]].into_iter().enumerate() {
            if i > 0 {
                rows.push((Spans::new(), PANEL));
            }
            for (key, what) in group {
                let mut l = Line::new(inner);
                l.push(bold(TEXT), &format!("{key:<19}"));
                l.push(ink(MUTED), what);
                rows.push((l.done(), PANEL));
            }
        }
        let h = (rows.len() + 2).min(f.h.saturating_sub(2));
        let area = Area::new((f.w - w) / 2, (f.h - h) / 2, w, h);
        let status = vec![(ink(MUTED), "any key closes".to_string())];
        f.panel(area, "keys", &status, ACCENT, &rows);
    }
}

fn push(history: &mut VecDeque<f64>, value: f64) {
    history.push_back(value.clamp(0.0, 1.0));
    while history.len() > HISTORY {
        history.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pid: u32, place: &str) -> Entry {
        Entry {
            since: gate::now() - 30,
            pid,
            place: place.into(),
            command: "cargo test --workspace".into(),
            usage: None,
        }
    }

    fn done(ended: u64, code: i32) -> Done {
        Done {
            ended,
            class: "build".into(),
            place: "hub".into(),
            command: format!("cargo build #{ended}"),
            ran: Duration::from_secs(68),
            waited: Duration::ZERO,
            peak: 1 << 30,
            code,
        }
    }

    /// Two builds running, one waiting, forty finished runs.
    fn busy() -> (View, Snapshot) {
        let config = Config::defaults(std::env::temp_dir().join("fgate-watch-test"));
        let snap = Snapshot {
            slots: vec![
                (
                    Class::Build,
                    vec![
                        Some(entry(11, "geothermal")),
                        None,
                        Some(entry(12, "smelter")),
                    ],
                ),
                (Class::Gpu, vec![None]),
                (Class::Now, vec![None]),
                (Class::Solo, vec![None]),
            ],
            outputs: vec![vec![None, None, None], vec![None], vec![None], vec![None]],
            waiting: vec![(Class::Build, entry(13, "spaceport"))],
            total: 64 << 30,
            free: 30 << 30,
            low: false,
            held: false,
            handed_back: false,
            config,
        };
        let mut view = View {
            interactive: true,
            mouse: true,
            ..View::default()
        };
        view.set_history(
            (0..40)
                .map(|i| done(5_000 - i, (i % 7 == 3) as i32))
                .collect(),
        );
        (view, snap)
    }

    fn press(view: &mut View, snap: &Snapshot, keys: &[Key]) {
        for key in keys {
            view.draw(snap, 0, 150, 40);
            view.handle(Event::Key(*key), snap);
        }
    }

    /// The row of the frame with `what` in it.
    fn row_with(f: &Frame, what: &str) -> usize {
        (0..f.h)
            .find(|&y| f.row(y).contains(what))
            .unwrap_or_else(|| panic!("no row shows {what}:\n{}", f.text()))
    }

    #[test]
    fn the_arrows_go_through_the_jobs_the_waiters_and_the_runs() {
        let (mut view, snap) = busy();
        assert_eq!(view.selected, None);
        press(&mut view, &snap, &[Key::Down]);
        let first = Target::Job {
            class: Class::Build,
            slot: 0,
            pid: 11,
        };
        assert_eq!(view.selected, Some(first.clone()));
        press(&mut view, &snap, &[Key::Down, Key::Char('j')]);
        assert_eq!(view.selected, Some(Target::waiter(&snap.waiting[0].1)));
        press(&mut view, &snap, &[Key::Down]);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[0])));
        press(
            &mut view,
            &snap,
            &[Key::Up, Key::Up, Key::Up, Key::Char('k')],
        );
        assert_eq!(view.selected, Some(first));
        press(&mut view, &snap, &[Key::End]);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[39])));
        press(&mut view, &snap, &[Key::Home, Key::Esc]);
        assert_eq!(view.selected, None);
    }

    #[test]
    fn the_selected_job_is_marked_and_a_click_selects() {
        let (mut view, snap) = busy();
        let f = view.draw(&snap, 0, 150, 40);
        let y = row_with(&f, "smelter");
        assert!(!f.row(y).contains('▌'));
        view.handle(Event::Click { x: 10, y }, &snap);
        assert_eq!(
            view.selected,
            Some(Target::Job {
                class: Class::Build,
                slot: 2,
                pid: 12
            })
        );
        let f = view.draw(&snap, 0, 150, 40);
        // The bar runs down the job's rows, on their own background.
        for y in y..y + 3 {
            assert!(f.row(y).contains("│▌"), "{}", f.row(y));
            assert_eq!(f.cells[y * 150 + 10].2, SELECT);
        }
        assert!(!f.row(row_with(&f, "geothermal")).contains('▌'));
        // The waiter, in the sidebar's line, and a run.
        let y = row_with(&f, "spaceport");
        view.handle(Event::Click { x: 120, y }, &snap);
        assert_eq!(view.selected, Some(Target::waiter(&snap.waiting[0].1)));
        let y = row_with(&f, "cargo build #4998");
        view.handle(Event::Click { x: 30, y }, &snap);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[2])));
        // A click on nothing leaves it.
        view.handle(Event::Click { x: 0, y: 0 }, &snap);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[2])));
    }

    #[test]
    fn the_recent_runs_scroll_to_the_selection_and_by_the_wheel() {
        let (mut view, snap) = busy();
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.text().contains("cargo build #5000"));
        assert!(!f.text().contains("cargo build #4961"));
        press(&mut view, &snap, &[Key::End]);
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.row(row_with(&f, "cargo build #4961")).contains('▌'));
        assert!(!f.text().contains("cargo build #5000"));
        assert!(f.text().contains(" of 40 "), "{}", f.text());
        // The wheel over the runs scrolls them and leaves the selection; elsewhere it moves the selection.
        let y = row_with(&f, "cargo build #4961");
        for _ in 0..20 {
            view.handle(Event::Wheel { x: 30, y, up: true }, &snap);
        }
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.text().contains("cargo build #5000"));
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[39])));
        view.handle(
            Event::Wheel {
                x: 30,
                y: 5,
                up: true,
            },
            &snap,
        );
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[38])));
    }

    #[test]
    fn a_selection_that_is_gone_is_dropped() {
        let (mut view, mut snap) = busy();
        press(&mut view, &snap, &[Key::Down]);
        snap.slots[0].1[0] = None;
        view.draw(&snap, 0, 150, 40);
        assert_eq!(view.selected, None);
    }

    #[test]
    fn the_keys_show_in_the_last_rows_and_can_be_clicked() {
        let (mut view, snap) = busy();
        let f = view.draw(&snap, 0, 150, 40);
        let last = f.row(38);
        assert!(
            last.contains(" ↑↓  select") && last.contains(" ?  keys"),
            "{last}"
        );
        assert!(last.ends_with(&format!("fgate {}  ", env!("CARGO_PKG_VERSION"))));
        let x = last.chars().take_while(|c| *c != '?').count();
        view.handle(Event::Click { x, y: 38 }, &snap);
        assert!(view.help);
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.text().contains("╭─ keys "), "{}", f.text());
        // Any key puts them away, and does nothing else.
        press(&mut view, &snap, &[Key::Down]);
        assert!(!view.help && view.selected.is_none());
        press(&mut view, &snap, &[Key::Char('m')]);
        assert!(!view.mouse);
        assert!(
            view.draw(&snap, 0, 150, 40)
                .row(39)
                .contains("the terminal's again")
        );
        press(&mut view, &snap, &[Key::Char('q')]);
        assert!(view.quit);
        // Without a terminal to press keys on, the commands show instead.
        view.interactive = false;
        assert!(
            view.draw(&snap, 0, 150, 40)
                .row(38)
                .contains("fgate peek <name>")
        );
    }

    #[test]
    fn frames_take_keys_and_clicks_by_name() {
        assert_eq!(event_named("down"), Some(Event::Key(Key::Down)));
        assert_eq!(
            event_named("click:12,5"),
            Some(Event::Click { x: 12, y: 5 })
        );
        assert_eq!(
            event_named("wheel:1,2,down"),
            Some(Event::Wheel {
                x: 1,
                y: 2,
                up: false
            })
        );
        assert_eq!(event_named("click:12"), None);
    }
}
