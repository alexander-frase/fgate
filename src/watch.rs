//! `fgate watch`: a live view of the gate in the terminal. Who holds each slot, what its job uses, how far its
//! build or its tests are and its newest lines of output (`watch_lines`), who waits, the machine's memory and CPU,
//! and the last commands that ran. It reads what the gate keeps on disk, so it can be started and stopped at any
//! time without touching anyone's place; it writes there only when asked to: a request for an fgate to end
//! (`gate::ask_to_end`), and changed settings (`Config::store`).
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
//! waiter or a finished run, and Enter or a second click opens it (`detail`): its facts, and its output to scroll
//! and search through; `x` ends a job or takes a waiter out of the line, after asking. The header names the other
//! views: every run of the history and the checkouts of the last day (`history`), and the settings to change in
//! place (`settings`). What the gate holds is read four times a second (`Snapshot`), as before; a key draws the
//! view again at once from what was read last. `fgate watch --frame [keys]` prints one frame as text after the
//! keys named, for tests.

mod detail;
mod history;
pub(crate) mod input;
mod overview;
mod screen;
mod settings;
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
use detail::{Asks, Detail};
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
/// An fgate that has not ended this long after it was asked to cannot hear the request: it is an older version.
const UNHEARD: Duration = Duration::from_secs(8);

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
    /// A checkout, in the checkouts view.
    Place(String),
    /// A setting, by its place in `config::SETTINGS`, in the settings view.
    Setting(usize),
    /// A key shown on the screen: a click presses it.
    Key(Key),
}

/// The views to choose from in the header.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Tab {
    #[default]
    Overview,
    History,
    Checkouts,
    Settings,
}

/// Each view with the key that shows it, and its name.
const TABS: [(char, &str, Tab); 4] = [
    ('1', "overview", Tab::Overview),
    ('2', "history", Tab::History),
    ('3', "checkouts", Tab::Checkouts),
    ('4', "settings", Tab::Settings),
];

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
    view.look(&snap);
    let mut read = Instant::now();
    let mut whole = Instant::now();
    let mut tick = 0usize;
    while !QUIT.load(Ordering::SeqCst) && !view.quit {
        if read.elapsed() >= FRAME {
            snap = Snapshot::read(Config::load());
            view.look(&snap);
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
    view.look(&snap);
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

    /// The memory ceiling of a job of `class`, in bytes: the whole machine's memory where there is none.
    fn ceiling(&self, class: Class) -> u64 {
        match self.config.mem_gb_for(class) {
            0 => self.total,
            gb => gb as u64 * (1 << 30),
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

/// A job to end or a waiter to take out of its line, as the question before it names them.
struct Ending {
    pid: u32,
    since: u64,
    place: String,
    command: String,
    waiter: bool,
}

/// What the view has seen of one running job.
#[derive(Default)]
struct Samples {
    /// Its CPU time when it was read last, and when that was.
    cpu_time: u64,
    at: Option<Instant>,
    /// Its share of the whole machine's CPU since the reading before.
    share: Option<f64>,
    /// Its memory, as a share of its ceiling, and its CPU share, one a second.
    memory: VecDeque<f64>,
    cpu: VecDeque<f64>,
}

/// What the view remembers between frames: the CPU and memory history, each job's last CPU reading, the history,
/// and what the person at the terminal has selected and opened.
#[derive(Default)]
struct View {
    cpu: VecDeque<f64>,
    memory: VecDeque<f64>,
    last_cpu: Option<(u64, u64)>,
    last_sample: Option<Instant>,
    /// What the view has seen of each running job, by its checkout and since when it holds its slot.
    jobs: HashMap<(String, u64), Samples>,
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
    /// The view on show, under whatever is opened.
    tab: Tab,
    /// The history view: the first run shown and where its list is, whether only failed runs are listed, the text
    /// they are narrowed to, and what is being typed for that after `/`.
    list_from: usize,
    list_area: Option<Area>,
    failed_only: bool,
    filter: String,
    filtering: Option<String>,
    /// The settings view: the file's values and what was changed here.
    edits: settings::Edits,
    /// The job, waiter or run opened from the overview or the history.
    open: Option<Detail>,
    /// The question on show before a job is ended or a waiter taken out of its line.
    confirm: Option<Ending>,
    /// The fgates asked to end, by process and since when they hold their slot or wait, and when they were asked.
    asked: Vec<(u32, u64, Instant)>,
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

    /// Takes each running job's memory and CPU once a second, and forgets the jobs that have ended.
    fn sample_jobs(&mut self, snap: &Snapshot) {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let mut running = Vec::new();
        for (class, holders) in &snap.slots {
            for e in holders.iter().flatten() {
                let key = (e.place.clone(), e.since);
                running.push(key.clone());
                let Some(usage) = e.usage else {
                    continue;
                };
                let seen = self.jobs.entry(key).or_default();
                let secs = seen.at.map(|at| at.elapsed().as_secs_f64());
                match secs {
                    // The job says what it uses once a second: read sooner, its CPU time may not have moved.
                    Some(secs) if secs < 1.5 => continue,
                    Some(secs) => {
                        let used = usage.cpu.saturating_sub(seen.cpu_time) as f64 / 1e7;
                        let share = (used / secs / threads).clamp(0.0, 1.0);
                        seen.share = Some(share);
                        push(&mut seen.cpu, share);
                    }
                    None => {}
                }
                let memory = if usage.memory > 0 {
                    usage.memory
                } else {
                    usage.peak
                };
                push(
                    &mut seen.memory,
                    memory as f64 / snap.ceiling(*class).max(1) as f64,
                );
                seen.cpu_time = usage.cpu;
                seen.at = Some(Instant::now());
            }
        }
        self.jobs.retain(|key, _| running.contains(key));
    }

    /// A running job's share of the whole machine's CPU, once it is known.
    fn job_share(&self, e: &Entry) -> Option<f64> {
        self.jobs.get(&(e.place.clone(), e.since))?.share
    }

    /// A running job's memory and CPU over the time the view has seen it, as two small graphs on one row.
    fn job_graphs(&self, e: &Entry, width: usize) -> Option<Spans> {
        let seen = self.jobs.get(&(e.place.clone(), e.since))?;
        if seen.memory.len() < 2 {
            return None;
        }
        let each = (width.saturating_sub(40) / 2).clamp(8, 60);
        let mut l = Line::new(width);
        l.push(ink(MUTED), "  mem ");
        l.push(ink(GREEN), &sparkline(&seen.memory, each));
        l.push(ink(MUTED), "  cpu ");
        l.push(ink(CYAN), &sparkline(&seen.cpu, each));
        l.push(
            ink(MUTED),
            &format!("  the last {}", span(seen.memory.len().min(each))),
        );
        Some(l.done())
    }

    /// Looks at the machine, the jobs, the history and what is opened again: once for each reading of the gate.
    fn look(&mut self, snap: &Snapshot) {
        self.sample();
        self.sample_jobs(snap);
        self.load_history(&snap.config);
        if let Some(open) = &mut self.open {
            open.refresh(snap);
        }
        // The file may have been changed elsewhere.
        if self.tab == Tab::Settings {
            self.edits.read(&snap.config);
        }
        self.follow_requests(snap);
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
            Some(Target::Place(_)) => self.tab == Tab::Checkouts,
            Some(Target::Setting(_)) => self.tab == Tab::Settings,
            Some(live) => snap.live().contains(live),
        };
        if !there {
            self.selected = None;
        }
        // Taken out for the frame, so the panels can borrow the view.
        let history = std::mem::take(&mut self.history);
        let mut f = match self.open.take() {
            Some(mut open) => {
                let mut f = Frame::new(cols, rows);
                self.header(&mut f, snap, tick, &history);
                let body = Area::new(2, 3, cols - 4, rows.saturating_sub(6));
                open.draw(self, &mut f, body, snap, &history, &self.run_ids);
                self.footer(&mut f, &snap.config, &open.keys(), open.typed());
                self.open = Some(open);
                f
            }
            None => match self.tab {
                Tab::Overview => self.overview(snap, tick, cols, rows, &history),
                Tab::History => self.history_view(snap, tick, cols, rows, &history),
                Tab::Checkouts => self.checkouts_view(snap, tick, cols, rows, &history),
                Tab::Settings => self.settings_view(snap, tick, cols, rows, &history),
            },
        };
        self.history = history;
        self.confirm_box(&mut f);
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
                if self.confirm.is_some() {
                    // An answer, or a click beside the question, which leaves things as they are.
                    match target.map(|(_, t)| t.clone()) {
                        Some(Target::Key(key @ Key::Char('y' | 'n'))) => self.key(key, snap),
                        _ => self.confirm = None,
                    }
                    return;
                }
                match target.map(|(_, t)| t.clone()) {
                    Some(Target::Key(key)) => self.key(key, snap),
                    // A click selects; a click on what is selected opens it.
                    Some(target) if self.selected.as_ref() == Some(&target) => self.enter(snap),
                    Some(target) => self.selected = Some(target),
                    None => {}
                }
            }
            Event::Wheel { x, y, up } => {
                if self.help || self.confirm.is_some() {
                    return;
                }
                if let Some(open) = &mut self.open {
                    open.scroll(if up {
                        -(WHEEL as isize)
                    } else {
                        WHEEL as isize
                    });
                    return;
                }
                let over = |a: Option<Area>| {
                    a.is_some_and(|a| x >= a.x && x < a.x + a.w && y >= a.y && y < a.y + a.h)
                };
                if self.tab == Tab::History && over(self.list_area) {
                    // The view keeps it within what it lists.
                    self.list_from = if up {
                        self.list_from.saturating_sub(WHEEL)
                    } else {
                        self.list_from + WHEEL
                    };
                } else if self.tab == Tab::Overview && over(self.recent_area) {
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
        if let Some(ending) = self.confirm.take() {
            // Only y ends it; any other key leaves things as they are.
            if key == Key::Char('y') {
                self.end(ending, snap);
            }
            return;
        }
        if let Some(open) = &mut self.open {
            // While a search is typed, every character is part of it.
            let typing = open.typing();
            match key {
                Key::Char('?') if !typing => self.help = true,
                Key::Char('m') if !typing => self.toggle_mouse(),
                Key::Char('x') if !typing => self.ask(snap),
                // Another view: this one closes for it.
                Key::Char(c) if !typing && TABS.iter().any(|(key, _, _)| *key == c) => {
                    self.close();
                    self.key(key, snap);
                }
                _ => match open.key(key) {
                    Asks::Nothing => {}
                    Asks::Say(text) => self.say(&text),
                    Asks::Close => self.close(),
                    Asks::Step(by) => {
                        // Its neighbour in the overview's order; at either end it stays as it is.
                        let here = open.target();
                        self.selected = Some(here.clone());
                        self.step(snap, by);
                        if self.selected != Some(here) {
                            self.enter(snap);
                        }
                    }
                },
            }
            return;
        }
        if self.tab == Tab::History && self.history_key(key) {
            return;
        }
        if self.tab == Tab::Settings && self.settings_key(key, snap) {
            return;
        }
        match key {
            Key::Char(c @ '1'..='9') => {
                if let Some((_, _, tab)) = TABS.iter().find(|(key, _, _)| *key == c) {
                    self.show(*tab);
                }
            }
            Key::Tab | Key::BackTab => {
                let at = TABS.iter().position(|(_, _, tab)| *tab == self.tab);
                let by = if key == Key::Tab { 1 } else { TABS.len() - 1 };
                self.show(TABS[(at.unwrap_or(0) + by) % TABS.len()].2);
            }
            Key::Up | Key::Char('k') => self.step(snap, -1),
            Key::Down | Key::Char('j') => self.step(snap, 1),
            Key::PageUp => self.step(snap, -PAGE),
            Key::PageDown => self.step(snap, PAGE),
            Key::Home => self.step(snap, isize::MIN),
            Key::End => self.step(snap, isize::MAX),
            Key::Enter => self.enter(snap),
            Key::Char('x') => self.ask(snap),
            Key::Esc => self.selected = None,
            Key::Char('?') => self.help = true,
            Key::Char('m') => self.toggle_mouse(),
            Key::Char('q') => self.quit = true,
            _ => {}
        }
    }

    /// Shows another of the views.
    fn show(&mut self, tab: Tab) {
        self.tab = tab;
        self.reveal = true;
    }

    /// What the arrows go through in the view on show, in its order.
    fn targets(&self, snap: &Snapshot) -> Vec<Target> {
        match self.tab {
            Tab::Overview => {
                let mut all = snap.live();
                all.extend(self.run_ids.iter().map(|id| Target::Run(*id)));
                all
            }
            Tab::History => self
                .listed(&self.history)
                .into_iter()
                .map(|i| Target::Run(self.run_ids[i]))
                .collect(),
            Tab::Checkouts => history::checkouts(snap, &self.history, gate::now())
                .into_iter()
                .map(|c| Target::Place(c.place))
                .collect(),
            Tab::Settings => (0..crate::config::SETTINGS.len())
                .map(Target::Setting)
                .collect(),
        }
    }

    /// Asks whether to end what is opened or selected: a running job, or a place in line.
    fn ask(&mut self, snap: &Snapshot) {
        let target = match &self.open {
            Some(open) => Some(open.target()),
            None => self.selected.clone(),
        };
        let found = match &target {
            Some(Target::Job { class, slot, pid }) => snap
                .slots
                .iter()
                .find(|(c, _)| c == class)
                .and_then(|(_, holders)| holders.get(*slot)?.as_ref())
                .filter(|e| e.pid == *pid)
                .map(|e| (e, false)),
            Some(Target::Waiter { pid, since }) => snap
                .waiting
                .iter()
                .find(|(_, e)| e.pid == *pid && e.since == *since)
                .map(|(_, e)| (e, true)),
            Some(Target::Run(_)) => {
                return self.say("a finished run has nothing left to end");
            }
            _ => None,
        };
        match found {
            Some((e, waiter)) => {
                self.confirm = Some(Ending {
                    pid: e.pid,
                    since: e.since,
                    place: e.place.clone(),
                    command: e.command.clone(),
                    waiter,
                });
            }
            None => {
                self.say("select a running job or a waiter first, with ↑↓ or a click: x ends it")
            }
        }
    }

    /// Leaves the request that was confirmed for the fgate it is for.
    fn end(&mut self, ending: Ending, snap: &Snapshot) {
        if !gate::ask_to_end(&snap.config, ending.pid, ending.since) {
            return self.say("could not leave the request in fgate's folder: nothing was ended");
        }
        self.say(&if ending.waiter {
            format!("asked {}'s fgate to leave the line", ending.place)
        } else {
            format!("asked {}'s fgate to end its command", ending.place)
        });
        self.asked.push((ending.pid, ending.since, Instant::now()));
    }

    /// Whether the fgate `e` was asked to end, and has not yet.
    fn ending(&self, e: &Entry) -> bool {
        self.asked
            .iter()
            .any(|(pid, since, _)| *pid == e.pid && *since == e.since)
    }

    /// Looks what became of the requests: one that was answered is done with; one that was not, after a while,
    /// went to an fgate that cannot hear it, and is taken back.
    fn follow_requests(&mut self, snap: &Snapshot) {
        let live = |pid: u32, since: u64| {
            let holders = snap.slots.iter().flat_map(|(_, h)| h.iter().flatten());
            let mut all = holders.chain(snap.waiting.iter().map(|(_, e)| e));
            all.find(|e| e.pid == pid && e.since == since)
                .map(|e| e.place.clone())
        };
        let mut unheard = None;
        self.asked
            .retain(|(pid, since, at)| match live(*pid, *since) {
                None => false,
                Some(place) if at.elapsed() >= UNHEARD => {
                    gate::forget_end(&snap.config, *pid, *since);
                    unheard = Some(place);
                    false
                }
                Some(_) => true,
            });
        if let Some(place) = unheard {
            self.say(&format!(
                "{place}'s fgate did not answer: it is an older version, which cannot be ended from here"
            ));
        }
    }

    /// The question before something is ended, in a box over the middle of the frame.
    fn confirm_box(&self, f: &mut Frame) {
        let Some(ending) = &self.confirm else {
            return;
        };
        let w = (f.w.saturating_sub(8)).min(86);
        let inner = w.saturating_sub(4);
        let mut rows = Rows::new();
        let mut l = Line::new(inner);
        l.push(bold(CYAN), &ending.place);
        l.push(
            ink(MUTED),
            if ending.waiter {
                " waits in line with"
            } else {
                " runs"
            },
        );
        rows.push((l.done(), PANEL));
        for piece in detail::wrapped(&ending.command, inner).into_iter().take(3) {
            rows.push((vec![(ink(TEXT), piece)], PANEL));
        }
        rows.push((Spans::new(), PANEL));
        let mut l = Line::new(inner);
        l.push(
            ink(MUTED),
            if ending.waiter {
                "Its fgate leaves the line and ends, as if interrupted."
            } else {
                "Its fgate ends the command and everything it started, and records the run."
            },
        );
        rows.push((l.done(), PANEL));
        rows.push((Spans::new(), PANEL));
        let mut l = Line::new(inner);
        let mut caps = Vec::new();
        let answers = [
            (
                "y",
                Key::Char('y'),
                if ending.waiter {
                    "take it out"
                } else {
                    "end it"
                },
            ),
            ("n", Key::Char('n'), "leave it"),
        ];
        for (cap, key, what) in answers {
            let from = l.width;
            l.push(KEYCAP, &format!(" {cap} "));
            l.push(ink(MUTED), &format!(" {what}"));
            caps.push((from, l.width - from, key));
            l.push(ink(MUTED), "     ");
        }
        let answer_row = rows.len();
        rows.push((l.done(), PANEL));
        let h = (rows.len() + 2).min(f.h.saturating_sub(2));
        let area = Area::new((f.w - w) / 2, (f.h - h) / 2, w, h);
        let title = if ending.waiter {
            "take it out of the line?"
        } else {
            "end this job?"
        };
        f.panel(area, title, &[], RED, &rows);
        if answer_row + 2 < h {
            for (x, w, key) in caps {
                let at = Area::new(area.x + 2 + x, area.y + 1 + answer_row, w, 1);
                f.hit(at, Target::Key(key));
            }
        }
    }

    /// Opens what is selected: a job, a waiter or a run; a checkout's runs in the history.
    fn enter(&mut self, snap: &Snapshot) {
        if let Some(Target::Place(place)) = &self.selected {
            self.filter = place.clone();
            self.failed_only = false;
            self.list_from = 0;
            self.selected = None;
            self.show(Tab::History);
            return;
        }
        if let Some(Target::Setting(_)) = self.selected {
            self.edits.typing = Some(String::new());
            return;
        }
        let opened = self
            .selected
            .as_ref()
            .and_then(|target| Detail::open(target, snap, &self.history, &self.run_ids));
        if opened.is_some() {
            self.open = opened;
        }
    }

    /// Back to the overview, with what was open selected there.
    fn close(&mut self) {
        if let Some(open) = self.open.take() {
            self.selected = Some(open.target());
            self.reveal = true;
        }
    }

    fn toggle_mouse(&mut self) {
        self.mouse = !self.mouse;
        self.say(if self.mouse {
            "the mouse selects jobs and runs again"
        } else {
            "the mouse is the terminal's again, to select text with: m takes it back"
        });
    }

    /// Moves the selection `by` places through the running jobs, the waiters and the finished runs; from nothing
    /// selected, to the first of them.
    fn step(&mut self, snap: &Snapshot, by: isize) {
        let all = self.targets(snap);
        if all.is_empty() {
            return;
        }
        let at = self
            .selected
            .as_ref()
            .and_then(|selected| all.iter().position(|t| t == selected));
        let to = match at {
            Some(at) => at.saturating_add_signed(by).min(all.len() - 1),
            None if by == isize::MAX => all.len() - 1,
            None => 0,
        };
        self.selected = Some(all[to].clone());
        self.reveal = true;
    }

    /// Shows a message in the last row for a while.
    fn say(&mut self, text: &str) {
        self.flash = Some((text.to_string(), Instant::now()));
    }

    /// The last rows: the keys of what is on show, each a place to click, with the version; then the newest
    /// message, or where the settings are.
    fn footer(
        &mut self,
        f: &mut Frame,
        config: &Config,
        keys: &[(&str, Key, &str)],
        typed: Option<String>,
    ) {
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
        let last = match (&typed, &self.flash) {
            (Some(typed), _) => (bold(TEXT), typed.clone()),
            (None, Some((text, _))) => (ink(AMBER), text.clone()),
            (None, None) => (ink(MUTED), format!("settings  {}", config.file().display())),
        };
        if width_of(&last.1) <= inner {
            f.spans(margin, f.h - 1, inner, &[last]);
        }
    }

    /// The keys, in a box over the middle of the frame.
    fn keys_box(&self, f: &mut Frame) {
        let keys: &[(&str, &str)] = &[
            (
                "↑ ↓  j k",
                "select a running job, a waiter or a finished run",
            ),
            (
                "PgUp PgDn",
                "ten at a time; Home and End, the first and the last",
            ),
            ("Enter", "open what is selected: its facts and its output"),
            (
                "x",
                "end the selected job, or take the selected waiter out of the line (it asks first)",
            ),
            ("Esc", "select nothing"),
        ];
        let opened: &[(&str, &str)] = &[
            ("↑ ↓  PgUp PgDn", "scroll the output; Home, its first line"),
            (
                "f  End",
                "follow the end again, as it does until you scroll",
            ),
            ("e  E", "the next and the last error or failed test"),
            (
                "/  n  N",
                "search for a text, then its next and its last place",
            ),
            ("w", "long lines in full, or cut at the edge"),
            ("← →", "the job or run before and after this one"),
            (
                "x",
                "end this job, or take this waiter out of the line (it asks first)",
            ),
            ("Esc  Backspace  q", "back to the overview"),
        ];
        let always: &[(&str, &str)] = &[
            (
                "1  2  3  4  Tab",
                "the overview, the history, the checkouts, the settings; Tab goes round",
            ),
            (
                "m",
                "give the mouse back to the terminal, to select text; again takes it back",
            ),
            ("?", "these keys"),
            ("q  Ctrl+C", "close"),
        ];
        let mouse: &[(&str, &str)] = &[
            (
                "click",
                "select what is under the mouse, open what is selected, press a key in the last rows",
            ),
            (
                "wheel",
                "scroll the recent runs or the output, or move the selection",
            ),
        ];
        let shell: &[(&str, &str)] = &[
            ("fgate peek <name>", "follow a job's output in a shell"),
            ("fgate status", "print the slots and the line once"),
        ];
        let history: &[(&str, &str)] = &[
            (
                "↑ ↓  PgUp PgDn",
                "select a run; Home and End, the newest and the oldest",
            ),
            ("Enter", "open the run: its facts and its output"),
            ("f", "the failed runs only, or all again"),
            (
                "/",
                "only the runs with a text in their checkout or command",
            ),
            ("Esc", "all runs again; then, select nothing"),
        ];
        let checkouts: &[(&str, &str)] = &[
            ("↑ ↓", "select a checkout"),
            ("Enter", "its runs, in the history"),
        ];
        let settings: &[(&str, &str)] = &[
            ("↑ ↓", "select a setting"),
            ("← →  - +", "one less, one more"),
            ("Enter", "type a value; Enter again sets it, Esc leaves it"),
            ("d", "its default"),
            (
                "s",
                "save what is changed into the settings file, which keeps its comments",
            ),
            ("Esc", "drop what is changed; then, select nothing"),
        ];
        let first = match (&self.open, self.tab) {
            (Some(_), _) => opened,
            (None, Tab::Overview) => keys,
            (None, Tab::History) => history,
            (None, Tab::Checkouts) => checkouts,
            (None, Tab::Settings) => settings,
        };
        let w = (f.w.saturating_sub(8)).min(96);
        let inner = w.saturating_sub(4);
        let mut rows = Rows::new();
        for (i, group) in [first, always, mouse, shell].into_iter().enumerate() {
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
            needs: None,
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
            summary: Default::default(),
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

    /// A folder of its own for a test that puts kept output on disk.
    fn in_dir(snap: &mut Snapshot, name: &str) {
        let dir = std::env::temp_dir().join(format!("fgate-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        snap.config.dir = dir;
    }

    /// A hundred lines of output, with a warning, an error, a failed test and a long line among them.
    fn output_lines() -> Vec<String> {
        let mut lines: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
        lines[10] = "warning: unused variable: `x`".into();
        lines[30] = "error[E0308]: mismatched types".into();
        lines[60] = "test terrain::heights ... FAILED".into();
        lines[95] = format!("long {}", "y".repeat(300));
        lines
    }

    fn shows(view: &mut View, snap: &Snapshot) -> String {
        view.draw(snap, 0, 150, 40).text()
    }

    #[test]
    fn enter_opens_a_job_with_its_whole_output_to_scroll_and_search() {
        let (mut view, mut snap) = busy();
        in_dir(&mut snap, "job");
        output::keep_whole(&snap.config, Class::Build, 0, 11, &output_lines());
        press(&mut view, &snap, &[Key::Down, Key::Enter]);
        assert!(view.open.is_some());
        let text = shows(&mut view, &snap);
        assert!(text.contains("geothermal · build slot 0"), "{text}");
        assert!(text.contains("cargo test --workspace"));
        assert!(text.contains("output · 100 lines · following the end"));
        // The end is on show, 28 rows of it.
        assert!(text.contains(" 100  line 99") && text.contains("  73  line 72"));
        assert!(!text.contains("line 71"));

        // The next error from the end is the first one, from the top; then the failed test, and around again.
        press(&mut view, &snap, &[Key::Char('e')]);
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.text().contains("past the end: on from the top"));
        let y = row_with(&f, "  31 ▸error[E0308]: mismatched types");
        // The error is red, and so is its place in the map of the whole at the right edge.
        assert_eq!(f.cells[y * 150 + 12].1.fg, RED);
        assert_eq!(f.cells[y * 150 + 145].0, '▐');
        let marked = (0..40)
            .filter(|y| f.cells[y * 150 + 145].1.fg == RED)
            .count();
        assert_eq!(marked, 2, "{}", f.text());
        press(&mut view, &snap, &[Key::Char('e')]);
        assert!(shows(&mut view, &snap).contains("  61 ▸test terrain::heights ... FAILED"));
        press(&mut view, &snap, &[Key::Char('e')]);
        assert!(shows(&mut view, &snap).contains("  31 ▸error[E0308]"));
        press(&mut view, &snap, &[Key::Char('E')]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("  61 ▸test") && text.contains("past the top: on from the end"));
        press(&mut view, &snap, &[Key::Char('E')]);
        assert!(shows(&mut view, &snap).contains("  31 ▸error[E0308]"));
        // From the top, scrolled there by hand, it is the next one down.
        press(&mut view, &snap, &[Key::Home]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("   1  line 0") && text.contains("output · 100 lines · 1–28"));
        press(&mut view, &snap, &[Key::Char('e')]);
        assert!(shows(&mut view, &snap).contains("  31 ▸error[E0308]"));

        // A search: what is typed is the search's, also a q; capitals count for nothing.
        let typed: Vec<Key> = "/LINE 4q".chars().map(Key::Char).collect();
        press(&mut view, &snap, &typed);
        assert!(shows(&mut view, &snap).contains("search: LINE 4q▏"));
        assert!(!view.quit);
        press(&mut view, &snap, &[Key::Backspace, Key::Enter]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("  41 ▸line 40"), "{text}");
        assert!(text.contains("searching \"line 4\""));
        press(&mut view, &snap, &[Key::Char('n')]);
        assert!(shows(&mut view, &snap).contains("  42 ▸line 41"));
        press(&mut view, &snap, &[Key::Char('N'), Key::Char('N')]);
        assert!(shows(&mut view, &snap).contains("   5 ▸line 4"));
        press(&mut view, &snap, &[Key::Char('N')]);
        assert!(shows(&mut view, &snap).contains("  50 ▸line 49"));
        let typed: Vec<Key> = "/zzz".chars().map(Key::Char).collect();
        press(&mut view, &snap, &typed);
        press(&mut view, &snap, &[Key::Enter]);
        assert!(shows(&mut view, &snap).contains("this output has no line with \"zzz\" in it"));

        // The end again, and long lines in full.
        press(&mut view, &snap, &[Key::End]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("following the end"));
        assert_eq!(text.lines().filter(|l| l.contains("yyyy")).count(), 1);
        press(&mut view, &snap, &[Key::Char('w')]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("· wrapped"));
        assert_eq!(text.lines().filter(|l| l.contains("yyyy")).count(), 3);
        assert!(text.contains(" 100  line 99"));

        // The wheel scrolls it; f follows the end again.
        view.handle(
            Event::Wheel {
                x: 20,
                y: 20,
                up: true,
            },
            &snap,
        );
        assert!(!shows(&mut view, &snap).contains("following the end"));
        press(&mut view, &snap, &[Key::Char('f')]);
        assert!(shows(&mut view, &snap).contains("following the end"));

        // Back, with the job still selected; a click on it opens it again.
        press(&mut view, &snap, &[Key::Esc]);
        assert!(view.open.is_none());
        let job = Target::Job {
            class: Class::Build,
            slot: 0,
            pid: 11,
        };
        assert_eq!(view.selected, Some(job));
        let f = view.draw(&snap, 0, 150, 40);
        let y = row_with(&f, "geothermal");
        view.handle(Event::Click { x: 10, y }, &snap);
        assert!(view.open.is_some());
        let _ = std::fs::remove_dir_all(&snap.config.dir);
    }

    #[test]
    fn output_that_comes_is_followed_and_a_job_that_ends_goes_on_as_its_run() {
        let (mut view, mut snap) = busy();
        in_dir(&mut snap, "ends");
        let mut lines = output_lines();
        output::keep_whole(&snap.config, Class::Build, 0, 11, &lines[..50]);
        snap.outputs[0][0] = Some(output::Kept {
            pid: 11,
            total: 50,
            lines: lines[40..50].to_vec(),
            current: vec!["Building [=====>   ] 12/80".into()],
            ..Default::default()
        });
        press(&mut view, &snap, &[Key::Down, Key::Enter]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("output · 50 lines · following the end"));
        // A line still in progress comes after the last complete one, without a number.
        assert!(text.contains("   …  Building [=====>   ] 12/80"), "{text}");

        // More comes: read on, and the end stays on show.
        output::keep_whole(&snap.config, Class::Build, 0, 11, &lines[..80]);
        snap.outputs[0][0].as_mut().unwrap().current.clear();
        view.open.as_mut().unwrap().refresh(&snap);
        let text = shows(&mut view, &snap);
        assert!(text.contains("output · 80 lines · following the end"));
        assert!(text.contains("  80  line 79") && !text.contains("Building ["));

        // It ends: the run it left is on show, with all its output and how it ended.
        lines.push("test result: FAILED. 99 passed; 1 failed".into());
        let since = snap.slots[0].1[0].as_ref().unwrap().since;
        let run = Done {
            ended: since + 30,
            class: "build".into(),
            place: "geothermal".into(),
            command: "cargo test --workspace".into(),
            ran: Duration::from_secs(30),
            waited: Duration::from_secs(4),
            peak: 3 << 30,
            code: 101,
            summary: Default::default(),
        };
        output::keep_run(&snap.config, &run, 11, &lines, true);
        snap.slots[0].1[0] = None;
        snap.outputs[0][0] = None;
        view.open.as_mut().unwrap().refresh(&snap);
        // Until the history has it, what was known of it stays.
        let text = shows(&mut view, &snap);
        assert!(text.contains("geothermal") && text.contains("cargo test --workspace"));
        assert!(text.contains("output · 101 lines"), "{text}");
        assert!(text.contains(" 101  test result: FAILED. 99 passed; 1 failed"));
        let mut history = vec![run];
        history.append(&mut view.history);
        view.set_history(history);
        let text = shows(&mut view, &snap);
        assert!(text.contains("geothermal · build"));
        assert!(text.contains("✗ exit 101"), "{text}");
        assert!(
            text.contains("ran 30s · waited 4s · peak memory 3.0 GB · exit 101"),
            "{text}"
        );
        // Closed, the run is what is selected.
        press(&mut view, &snap, &[Key::Esc]);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[0])));
        let _ = std::fs::remove_dir_all(&snap.config.dir);
    }

    #[test]
    fn a_run_or_a_job_without_its_whole_output_shows_the_last_lines_kept() {
        let (mut view, mut snap) = busy();
        in_dir(&mut snap, "last");
        // A job of an older fgate, which keeps the last lines only.
        snap.outputs[0][2] = Some(output::Kept {
            pid: 12,
            total: 250,
            lines: vec!["line 247".into(), "line 248".into(), "line 249".into()],
            current: Vec::new(),
            ..Default::default()
        });
        press(&mut view, &snap, &[Key::Down, Key::Down, Key::Enter]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("smelter · build slot 2"));
        assert!(
            text.contains("output · the last 3 of 250 lines · following the end"),
            "{text}"
        );
        assert!(text.contains(" 248  line 247") && text.contains(" 250  line 249"));

        // → goes on to the waiter, which has no output yet, then to the newest run, whose output is not kept.
        press(&mut view, &snap, &[Key::Right]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("spaceport · build line"), "{text}");
        assert!(text.contains("#1 in the build line · waiting for 3"));
        assert!(text.contains("it has not started yet"));
        press(&mut view, &snap, &[Key::Right]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("cargo build #5000") && text.contains("✓ ended"));
        assert!(text.contains("its output is not kept"));

        // A run with its last lines kept, by an fgate that kept no more.
        let lines: Vec<String> = (0..70).map(|i| format!("out {i}")).collect();
        output::keep_run(&snap.config, &view.history[1], 9, &lines, false);
        press(&mut view, &snap, &[Key::Right]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("cargo build #4999"));
        assert!(
            text.contains("output · the last 40 of 70 lines · 42–70"),
            "{text}"
        );
        assert!(text.contains("  70  out 69") && text.contains("  42  out 41"));
        // ← back to the newest run; at the first job, ← changes nothing.
        press(&mut view, &snap, &[Key::Left]);
        assert!(shows(&mut view, &snap).contains("cargo build #5000"));
        press(&mut view, &snap, &[Key::Left, Key::Left, Key::Left]);
        assert!(shows(&mut view, &snap).contains("geothermal · build slot 0"));
        press(&mut view, &snap, &[Key::Home, Key::Left]);
        assert!(shows(&mut view, &snap).contains("geothermal · build slot 0"));
        let _ = std::fs::remove_dir_all(&snap.config.dir);
    }

    #[test]
    fn a_waiter_on_show_becomes_its_job_when_its_turn_comes() {
        let (mut view, mut snap) = busy();
        in_dir(&mut snap, "turn");
        snap.waiting[0].1.needs = Some("C:\\code\\spaceport\\target\\debug".into());
        press(
            &mut view,
            &snap,
            &[Key::Down, Key::Down, Key::Down, Key::Enter],
        );
        let text = shows(&mut view, &snap);
        assert!(text.contains("spaceport · build line") && text.contains("waiting 3"));
        assert!(text.contains("one build at a time"), "{text}");

        let (_, waiter) = snap.waiting.remove(0);
        snap.slots[0].1[1] = Some(waiter);
        view.open.as_mut().unwrap().refresh(&snap);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("spaceport · build slot 1") && text.contains("running"),
            "{text}"
        );
        // And when that is over without a run kept, it says so and stays.
        snap.slots[0].1[1] = None;
        view.open.as_mut().unwrap().refresh(&snap);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("spaceport · build slot 1") && text.contains("ended"),
            "{text}"
        );
    }

    /// Runs of three checkouts in the last hours, newest first; every fourth of `hub` failed.
    fn day(now: u64) -> Vec<Done> {
        (0..30)
            .map(|i| Done {
                ended: now - 60 * (i + 1),
                class: "build".into(),
                place: ["hub", "geothermal", "Smelter"][i as usize % 3].into(),
                command: if i % 2 == 0 {
                    "cargo test --workspace"
                } else {
                    "cargo clippy"
                }
                .into(),
                ran: Duration::from_secs(100),
                waited: Duration::from_secs(10),
                peak: 1 << 30,
                code: (i % 12 == 0) as i32,
                summary: Default::default(),
            })
            .collect()
    }

    #[test]
    fn the_history_view_lists_all_runs_and_narrows_them() {
        let (mut view, snap) = busy();
        view.set_history(day(gate::now()));
        press(&mut view, &snap, &[Key::Char('2')]);
        assert_eq!(view.tab, Tab::History);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("╭─ history ─") && text.contains("30 runs"),
            "{text}"
        );
        // The view on show is named in the header, and a click on another's key shows that one.
        let f = view.draw(&snap, 0, 150, 40);
        assert!(
            f.row(1).contains(" 2 history ") && !f.row(1).contains("overview"),
            "{}",
            f.row(1)
        );
        let wide = view.draw(&snap, 0, 170, 40);
        let names = " 1  overview   2 history    3  checkouts   4  settings";
        assert!(wide.row(1).contains(names), "{}", wide.row(1));

        // The arrows go through the runs listed, and Enter opens one.
        press(&mut view, &snap, &[Key::Down, Key::Down]);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[1])));
        press(&mut view, &snap, &[Key::Char('f')]);
        let text = shows(&mut view, &snap);
        assert!(text.contains("3 runs (30 in all) · failed only"), "{text}");
        press(&mut view, &snap, &[Key::Home, Key::Down]);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[12])));
        press(&mut view, &snap, &[Key::Enter]);
        assert!(view.open.is_some());
        // → in the opened run goes to the next one listed, not to the next of all.
        press(&mut view, &snap, &[Key::Right, Key::Esc]);
        assert_eq!(view.selected, Some(Target::Run(view.run_ids[24])));
        assert_eq!(view.tab, Tab::History);

        // A filter, typed: capitals count for nothing, a q is part of it, and it narrows as it is typed.
        press(&mut view, &snap, &[Key::Char('f')]);
        let typed: Vec<Key> = "/SMELTq".chars().map(Key::Char).collect();
        press(&mut view, &snap, &typed);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("filter: SMELTq▏") && text.contains("no run is like that"),
            "{text}"
        );
        assert!(!view.quit);
        press(&mut view, &snap, &[Key::Backspace, Key::Enter]);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("10 runs (30 in all) · with \"SMELT\""),
            "{text}"
        );
        assert!(
            text.contains("Smelter") && !text.contains("geothermal") && !text.contains("hub  ")
        );
        // Esc: first all runs again, then nothing selected.
        press(&mut view, &snap, &[Key::Down, Key::Esc]);
        assert!(view.filter.is_empty() && view.selected.is_some());
        press(&mut view, &snap, &[Key::Esc]);
        assert_eq!(view.selected, None);

        // It scrolls to the selection and by the wheel; 1 and Tab go to the other views.
        let f = view.draw(&snap, 0, 150, 20);
        assert!(f.text().contains("1–11 of 30"));
        view.handle(
            Event::Wheel {
                x: 20,
                y: 8,
                up: false,
            },
            &snap,
        );
        assert!(view.draw(&snap, 0, 150, 20).text().contains("4–14 of 30"));
        press(&mut view, &snap, &[Key::End]);
        assert!(view.draw(&snap, 0, 150, 20).text().contains("20–30 of 30"));
        press(&mut view, &snap, &[Key::Tab]);
        assert_eq!(view.tab, Tab::Checkouts);
        press(&mut view, &snap, &[Key::Tab]);
        assert_eq!(view.tab, Tab::Settings);
        press(&mut view, &snap, &[Key::Tab]);
        assert_eq!(view.tab, Tab::Overview);
        press(&mut view, &snap, &[Key::BackTab]);
        assert_eq!(view.tab, Tab::Settings);
        press(&mut view, &snap, &[Key::Char('1')]);
        assert_eq!(view.tab, Tab::Overview);
        let f = view.draw(&snap, 0, 150, 40);
        let x = at(&f.row(1), " 2 ");
        view.handle(Event::Click { x: x + 1, y: 1 }, &snap);
        assert_eq!(view.tab, Tab::History);
        // With a run opened, a view's key closes it and shows the view.
        press(&mut view, &snap, &[Key::Down, Key::Enter, Key::Char('3')]);
        assert!(view.open.is_none() && view.tab == Tab::Checkouts);
    }

    #[test]
    fn the_checkouts_view_sums_up_each_checkout_and_leads_to_its_runs() {
        let (mut view, snap) = busy();
        view.set_history(day(gate::now()));
        press(&mut view, &snap, &[Key::Char('3')]);
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.text().contains("╭─ checkouts ─") && f.text().contains("5 in the last 24 h"));
        // Those that run come first, then those that wait, then the others by their newest run.
        let order: Vec<usize> = ["geothermal", "smelter", "spaceport", "hub", "Smelter"]
            .iter()
            .map(|place| row_with(&f, &format!("│ {place} ")))
            .collect();
        assert!(
            order.windows(2).all(|w| w[0] < w[1]),
            "{order:?}\n{}",
            f.text()
        );
        let row = f.row(order[0]);
        assert!(
            row.contains("runs in build 3") && row.contains("16m40s     1m40s"),
            "{row}"
        );
        assert!(row.contains("   10       —  "), "{row}");
        assert!(row.contains("2m ✓ cargo clippy"), "{row}");
        assert!(f.row(order[2]).contains("#1 in build line 3"));
        let hub = f.row(order[3]);
        assert!(
            hub.contains("—                        10       3  ")
                && hub.contains("1m ✗ cargo test"),
            "{hub}"
        );

        // Enter on a checkout shows its runs in the history.
        press(
            &mut view,
            &snap,
            &[Key::Down, Key::Down, Key::Down, Key::Down],
        );
        assert_eq!(view.selected, Some(Target::Place("hub".into())));
        let f = view.draw(&snap, 0, 150, 40);
        assert!(f.row(order[3]).contains("│▌hub"));
        press(&mut view, &snap, &[Key::Enter]);
        assert_eq!((view.tab, view.filter.as_str()), (Tab::History, "hub"));
        assert!(shows(&mut view, &snap).contains("10 runs (30 in all) · with \"hub\""));
        // A click selects a checkout, a second one opens it.
        press(&mut view, &snap, &[Key::Char('3')]);
        let f = view.draw(&snap, 0, 150, 40);
        let y = row_with(&f, "│ Smelter ");
        view.handle(Event::Click { x: 30, y }, &snap);
        assert_eq!(view.selected, Some(Target::Place("Smelter".into())));
        view.draw(&snap, 0, 150, 40);
        view.handle(Event::Click { x: 30, y }, &snap);
        assert_eq!((view.tab, view.filter.as_str()), (Tab::History, "Smelter"));
    }

    #[test]
    fn x_asks_first_and_y_leaves_the_request_for_that_fgate_alone() {
        let (mut view, mut snap) = busy();
        in_dir(&mut snap, "end");
        let asked = |snap: &Snapshot, pid: u32, since: u64| {
            snap.config
                .dir
                .join("end")
                .join(format!("{pid}-{since}"))
                .exists()
        };
        // Nothing selected, or a finished run: nothing to end.
        press(&mut view, &snap, &[Key::Char('x')]);
        assert!(view.confirm.is_none());
        assert!(shows(&mut view, &snap).contains("select a running job or a waiter first"));
        press(&mut view, &snap, &[Key::End, Key::Char('x')]);
        assert!(shows(&mut view, &snap).contains("a finished run has nothing left to end"));

        // A job: the question names it; any key but y leaves it running.
        press(&mut view, &snap, &[Key::Home, Key::Char('x')]);
        let f = view.draw(&snap, 0, 150, 40);
        let text = f.text();
        assert!(
            text.contains("╭─ end this job? ─") && text.contains("geothermal runs"),
            "{text}"
        );
        assert!(text.contains("cargo test --workspace") && text.contains(" y  end it"));
        press(&mut view, &snap, &[Key::Char('q')]);
        let since = snap.slots[0].1[0].as_ref().unwrap().since;
        assert!(view.confirm.is_none() && !view.quit && !asked(&snap, 11, since));
        // The footer offers x while a job is selected; a click beside the question leaves things too.
        let f = view.draw(&snap, 0, 150, 40);
        let x = at(&f.row(38), " x ");
        view.handle(Event::Click { x: x + 1, y: 38 }, &snap);
        assert!(view.confirm.is_some());
        view.draw(&snap, 0, 150, 40);
        view.handle(Event::Click { x: 3, y: 3 }, &snap);
        assert!(view.confirm.is_none() && !asked(&snap, 11, since));

        // y, typed or clicked, asks its fgate, and the job's card says so until it is gone.
        press(&mut view, &snap, &[Key::Char('x')]);
        let f = view.draw(&snap, 0, 150, 40);
        let y = row_with(&f, " y  end it");
        let x = at(&f.row(y), " y ");
        view.handle(Event::Click { x: x + 1, y }, &snap);
        assert!(view.confirm.is_none() && asked(&snap, 11, since));
        assert!(!asked(&snap, 12, since) && !asked(&snap, 11, since + 1));
        let f = view.draw(&snap, 0, 150, 40);
        assert!(
            f.text()
                .contains("asked geothermal's fgate to end its command")
        );
        assert!(
            f.row(row_with(&f, "geothermal  ")).contains("ending…"),
            "{}",
            f.text()
        );
        assert!(!f.row(row_with(&f, "smelter  ")).contains("ending…"));
        snap.slots[0].1[0] = None;
        view.follow_requests(&snap);
        assert!(view.asked.is_empty());

        // A waiter, from its opened view; and an fgate that does not answer is an older one: the request goes.
        press(
            &mut view,
            &snap,
            &[Key::Home, Key::Down, Key::Enter, Key::Char('x')],
        );
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("╭─ take it out of the line? ─") && text.contains("spaceport waits"),
            "{text}"
        );
        press(&mut view, &snap, &[Key::Char('y')]);
        let waits = snap.waiting[0].1.since;
        assert!(asked(&snap, 13, waits));
        assert!(shows(&mut view, &snap).contains("asked spaceport's fgate to leave the line"));
        view.follow_requests(&snap);
        assert_eq!(view.asked.len(), 1);
        if let Some(long_ago) = Instant::now().checked_sub(UNHEARD) {
            view.asked[0].2 = long_ago;
            view.follow_requests(&snap);
            assert!(view.asked.is_empty() && !asked(&snap, 13, waits));
            assert!(
                shows(&mut view, &snap)
                    .contains("spaceport's fgate did not answer: it is an older version")
            );
        }
        let _ = std::fs::remove_dir_all(&snap.config.dir);
    }

    #[test]
    fn the_settings_view_changes_values_and_saves_them_into_the_file() {
        let (mut view, mut snap) = busy();
        in_dir(&mut snap, "settings");
        let row = |key: &str, value: &str| format!("{key:<20}{value}");
        press(&mut view, &snap, &[Key::Char('4')]);
        let f = view.draw(&snap, 0, 150, 40);
        let text = f.text();
        assert!(
            text.contains("╭─ settings ─") && text.contains("config.txt"),
            "{text}"
        );
        assert!(
            text.contains(&row("build_slots", "1 ")) && text.contains(&row("cpu_percent", "40%"))
        );
        assert!(text.contains(&row("capture", "on")) && text.contains(&row("night_from", "23:00")));
        // Of the limits the night has its own of, the day's count now.
        assert!(
            f.row(row_with(&f, "│ build_slots "))
                .contains("● builds and test runs at once")
        );
        assert!(!f.row(row_with(&f, "│ night_build_slots ")).contains('●'));
        // Nothing is selected yet: nothing to change.
        press(&mut view, &snap, &[Key::Right]);
        assert!(shows(&mut view, &snap).contains("select a setting first"));

        // → and ← change the selected one, within what it can be; back at the file's value, nothing is changed.
        press(&mut view, &snap, &[Key::Down, Key::Right, Key::Char('+')]);
        let text = shows(&mut view, &snap);
        assert!(text.contains(&row("build_slots", "3  was 1")), "{text}");
        assert!(text.contains("1 changed, not saved yet"));
        press(
            &mut view,
            &snap,
            &[Key::Left, Key::Left, Key::Char('-'), Key::Left],
        );
        let text = shows(&mut view, &snap);
        assert!(
            text.contains(&row("build_slots", "1 ")) && !text.contains("not saved yet"),
            "{text}"
        );

        // Enter types a value: digits only, and they do not change the view; more than the most is the most.
        press(&mut view, &snap, &[Key::End, Key::Home]);
        for _ in 0..5 {
            press(&mut view, &snap, &[Key::Down]);
        }
        assert_eq!(view.selected, Some(Target::Setting(5)));
        press(
            &mut view,
            &snap,
            &[Key::Enter, Key::Char('5'), Key::Char('x'), Key::Char('2')],
        );
        let text = shows(&mut view, &snap);
        assert!(text.contains(&row("cpu_percent", "52▏ 0 to 100")), "{text}");
        assert!(text.contains("cpu_percent = 52▏") && view.tab == Tab::Settings);
        press(
            &mut view,
            &snap,
            &[Key::Backspace, Key::Char('5'), Key::Enter],
        );
        assert!(shows(&mut view, &snap).contains(&row("cpu_percent", "55%  was 40%")));
        press(
            &mut view,
            &snap,
            &[
                Key::Enter,
                Key::Char('9'),
                Key::Char('9'),
                Key::Char('9'),
                Key::Enter,
            ],
        );
        assert!(shows(&mut view, &snap).contains(&row("cpu_percent", "100%  was 40%")));
        press(&mut view, &snap, &[Key::Enter, Key::Char('7'), Key::Esc]);
        assert!(shows(&mut view, &snap).contains(&row("cpu_percent", "100%  was 40%")));
        // d is the default; Esc drops what is changed, and only then the selection.
        press(&mut view, &snap, &[Key::Char('d')]);
        assert!(!shows(&mut view, &snap).contains("not saved yet"));
        press(
            &mut view,
            &snap,
            &[Key::Right, Key::Up, Key::Left, Key::Esc],
        );
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("dropped 2 changes") && !text.contains("not saved yet"),
            "{text}"
        );
        assert_eq!(view.selected, Some(Target::Setting(4)));
        assert!(!snap.config.file().exists());

        // s writes the changes into the file, with its comments; the view then shows the file again.
        press(&mut view, &snap, &[Key::Char('s')]);
        assert!(shows(&mut view, &snap).contains("nothing is changed"));
        press(&mut view, &snap, &[Key::Right, Key::Char('s')]);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains("saved jobs: commands that start from now on use it"),
            "{text}"
        );
        assert!(text.contains(&row("jobs", "7 ")) && !text.contains("not saved yet"));
        let file = std::fs::read_to_string(snap.config.file()).unwrap();
        assert!(
            file.contains("unless it sets its own:\njobs = 7\n# Each gated"),
            "{file}"
        );
        // A change made to the file elsewhere shows at the next look; one made here stays beside it.
        press(&mut view, &snap, &[Key::Left]);
        std::fs::write(snap.config.file(), file.replace("mem_gb = ", "mem_gb = 1")).unwrap();
        view.edits.read(&snap.config);
        let text = shows(&mut view, &snap);
        assert!(
            text.contains(&row("jobs", "6  was 7"))
                && text.contains(&row("night_mem_gb", "110 GB")),
            "{text}"
        );

        // A click selects a setting, a second one types its value; Esc at last selects nothing.
        let f = view.draw(&snap, 0, 150, 40);
        let y = row_with(&f, "│ night_until ");
        view.handle(Event::Click { x: 12, y }, &snap);
        assert_eq!(view.selected, Some(Target::Setting(9)));
        view.draw(&snap, 0, 150, 40);
        view.handle(Event::Click { x: 12, y }, &snap);
        assert_eq!(view.edits.typing.as_deref(), Some(""));
        press(&mut view, &snap, &[Key::Esc, Key::Esc, Key::Esc]);
        assert_eq!(view.selected, None);
        // In a short terminal the list scrolls to the selected setting.
        press(&mut view, &snap, &[Key::End]);
        let f = view.draw(&snap, 0, 150, 16);
        assert!(
            f.text().contains("▌watch_lines") && !f.text().contains("build_slots  "),
            "{}",
            f.text()
        );
        let _ = std::fs::remove_dir_all(&snap.config.dir);
    }
}
