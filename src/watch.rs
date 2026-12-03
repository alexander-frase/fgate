//! `fgate watch`: a live view of the gate in the terminal. Who holds each slot, what its job uses and its newest
//! lines of output (`watch_lines`), who waits, the machine's memory and CPU, and the last commands that ran. It only
//! reads what the gate keeps on disk, so it can be started and stopped at any time without touching anyone's place.
//!
//! The screen is drawn as panels on a dark background, under a header that sums up the gate in a few chips (how
//! many run and wait, free memory, recent failures). From `WIDE` columns the jobs and the recent runs fill a column
//! on the left, and the machine, the line and the limits sit in a sidebar on the right; narrower, the machine goes on
//! top and the line follows the jobs. Each frame is built whole as a grid of cells and written over the last one.
//!
//! The sidebar also sums up the last 24 hours from the history (`stats`): how many runs and how many failed, how
//! busy the slots were, each class's run times and waits, and the longest, heaviest and busiest; narrower, that is
//! one row under the machine.

mod overview;
mod screen;
mod stats;

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use crate::config::Config;
use crate::gate::{self, Class, Done, Entry};
use crate::sys::{self as job, QUIT};
use screen::Frame;

/// How often the view redraws.
const FRAME: Duration = Duration::from_millis(250);
/// CPU and memory samples kept for the graphs (one a second): enough to fill a wide terminal.
const HISTORY: usize = 150;

pub fn run() -> ExitCode {
    job::catch_quit();
    let mut stdout = std::io::stdout();
    // Own screen, no cursor, a window title.
    let _ = write!(stdout, "\x1b[?1049h\x1b[?25l\x1b]0;fgate watch\x07");

    let mut view = View::default();
    let mut tick = 0usize;
    while !QUIT.load(Ordering::SeqCst) {
        let config = Config::load();
        view.sample();
        let (cols, rows) = job::console_size();
        let frame = view.draw(&config, tick, cols.max(40), rows.max(10));
        let _ = stdout.write_all(frame.render().as_bytes());
        let _ = stdout.flush();
        tick += 1;
        std::thread::sleep(FRAME);
    }
    let _ = write!(stdout, "\x1b[0m\x1b[?25h\x1b[?1049l");
    let _ = stdout.flush();
    ExitCode::SUCCESS
}

/// What the view remembers between frames: the CPU and memory history, and each job's last CPU reading.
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
    /// The whole history, newest first, read again only when the file changes.
    history: Vec<Done>,
    history_stamp: Option<(SystemTime, u64)>,
}

/// What one frame shows, read once.
struct State {
    slots: Vec<(Class, Vec<Option<Entry>>)>,
    waiting: Vec<(Class, Entry)>,
    total: u64,
    free: u64,
    /// Less memory free than a second job needs.
    low: bool,
    /// Waiters are held for memory, not for a slot.
    held: bool,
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
            self.history = gate::history(config, usize::MAX);
            self.history_stamp = stamp;
        }
    }

    fn draw(&mut self, config: &Config, tick: usize, cols: usize, rows: usize) -> Frame {
        self.load_history(config);
        // Taken out for the frame, so the panels can borrow the view.
        let history = std::mem::take(&mut self.history);
        let f = self.draw_with(config, tick, cols, rows, &history);
        self.history = history;
        f
    }
}

fn push(history: &mut VecDeque<f64>, value: f64) {
    history.push_back(value.clamp(0.0, 1.0));
    while history.len() > HISTORY {
        history.pop_front();
    }
}
