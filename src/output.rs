//! A gated command's output, kept for `fgate peek` and `fgate watch`.
//!
//! When fgate's own output goes to a pipe or a file (an agent's shell), nobody but the agent sees what a long job
//! is doing. So fgate passes the command's output on unchanged and keeps its last lines in
//! `output/<class>-<slot>.txt` in its folder, written again twice a second. When the command ends, its last lines
//! move to `output/runs/`, which keeps the newest runs, so `fgate peek` can also show how a run ended. A stream that
//! goes to a terminal is left alone: whoever sits there sees it, with its colours and progress bars. `capture = 0`
//! turns it off.
//!
//! A kept file starts with `fgate-output <pid> <lines so far> <complete lines here>`, then those complete lines,
//! then any line still in progress. A run's file has its history line (`gate::Done`) before that.
//!
//! Beside the last lines, the whole output is kept too, for `fgate watch` to scroll through: every complete line
//! is added to `output/<class>-<slot>.log` as it comes (after a first line `fgate-log <pid>`), up to `LOG_BYTES`.
//! When the command ends, that file moves to `output/runs/` beside the run's last lines, and goes when they go.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::gate::{self, CLASSES, Class, Done, Entry};
use crate::progress::{Progress, Reader};
use crate::sys::{self, QUIT};

/// Lines kept while a command runs.
const KEEP_LINES: usize = 200;
/// Lines kept of a finished run.
const RUN_LINES: usize = 40;
/// Finished runs kept.
const RUNS_KEPT: usize = 50;
/// Characters kept of one line.
const LINE_MAX: usize = 500;
/// How often the kept lines are written while the command runs.
const WRITE_EVERY: Duration = Duration::from_millis(500);
/// How long the rest of the output may take once the command has ended (something it left running can hold the
/// output open).
const DRAIN: Duration = Duration::from_secs(2);
/// How often `fgate peek` looks again.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);
const HEADER: &str = "fgate-output";
/// The most of one command's whole output that is kept; what comes after is passed on, but not kept.
const LOG_BYTES: u64 = 4 << 20;
const LOG_HEADER: &str = "fgate-log";
/// How long a whole output may lie in `output/runs/` without its run before it is taken for left over.
const LOG_ALONE: Duration = Duration::from_secs(60);

/// A command's whole output on its way to a file: every complete line, until the file is full.
struct LogFile {
    file: BufWriter<File>,
    bytes: u64,
    most: u64,
}

impl LogFile {
    /// Starts the file, saying whose output it is.
    fn create(path: &Path, most: u64) -> Option<LogFile> {
        let mut file = BufWriter::new(File::create(path).ok()?);
        writeln!(file, "{LOG_HEADER} {}", std::process::id()).ok()?;
        file.flush().ok()?;
        Some(LogFile {
            file,
            bytes: 0,
            most,
        })
    }

    fn line(&mut self, line: &str) {
        if self.bytes > self.most {
            return;
        }
        let _ = writeln!(self.file, "{line}");
        self.bytes += line.len() as u64 + 1;
        if self.bytes > self.most {
            let _ = writeln!(
                self.file,
                "… fgate kept no more of this output ({} MB are kept of each run)",
                self.most >> 20
            );
        }
    }
}

/// The last lines of a command's output, from both of its streams in the order they came.
#[derive(Default)]
pub struct Tail {
    lines: VecDeque<String>,
    /// Complete lines so far, also those no longer kept.
    total: u64,
    /// Each stream's line in progress, as it came.
    partial: [Vec<u8>; 2],
    changed: bool,
    /// Where every complete line goes too, when the whole output is kept.
    log: Option<LogFile>,
    /// What the lines say of how far the command is, and when it started, to say when it began to compile and to
    /// test.
    reader: Reader,
    started: Option<Instant>,
}

impl Tail {
    /// Takes what stream 0 (stdout) or 1 (stderr) wrote.
    pub fn feed(&mut self, stream: usize, bytes: &[u8]) {
        self.changed = true;
        let mut rest = bytes;
        while let Some(at) = rest.iter().position(|&b| b == b'\n') {
            let mut line = std::mem::take(&mut self.partial[stream]);
            line.extend_from_slice(&rest[..at]);
            let line = clean(&String::from_utf8_lossy(&line));
            if let Some(log) = &mut self.log {
                log.line(&line);
            }
            let secs = self.started.map_or(0, |at| at.elapsed().as_secs() as u32);
            self.reader.line(&line, secs);
            self.lines.push_back(line);
            self.total += 1;
            while self.lines.len() > KEEP_LINES {
                self.lines.pop_front();
            }
            rest = &rest[at + 1..];
        }
        let partial = &mut self.partial[stream];
        partial.extend_from_slice(rest);
        // A line that never ends (a progress bar drawn again and again after `\r`) keeps only its newest part.
        if partial.len() > 16 * 1024 {
            partial.drain(..partial.len() - 4 * 1024);
        }
    }

    /// The kept file's text, with at most `last` complete lines.
    fn text(&self, last: usize) -> String {
        let keep = self.lines.len().min(last);
        // After the four numbers older fgates read, what the output said so far, on the same line.
        let said = self.reader.progress.json(true);
        let mut text = format!(
            "{HEADER} {} {} {keep}{}{said}\n",
            std::process::id(),
            self.total,
            if said.is_empty() { "" } else { " " }
        );
        for line in self.lines.iter().skip(self.lines.len() - keep) {
            text += line;
            text.push('\n');
        }
        for partial in &self.partial {
            let line = clean(&String::from_utf8_lossy(partial));
            if !line.is_empty() {
                text += &line;
                text.push('\n');
            }
        }
        text
    }

    /// Writes what the whole output's file holds back so far to the disk.
    fn flush_log(&mut self) {
        if let Some(log) = &mut self.log {
            let _ = log.file.flush();
        }
    }
}

/// One line made fit to show: what a terminal would show after the last carriage return, without colour codes or
/// other control characters, and at most `LINE_MAX` characters.
fn clean(line: &str) -> String {
    let line = line.trim_end_matches(['\r', '\n']);
    let line = line.rsplit('\r').next().unwrap_or(line);
    let mut out = String::new();
    let mut n = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: parameters up to a final byte, such as `\x1b[1;31m` or `\x1b[K`.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ST, such as a window title or a hyperlink.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => {
                out.push_str("    ");
                n += 4;
            }
            c if c.is_control() => {}
            c => {
                out.push(c);
                n += 1;
            }
        }
        if n >= LINE_MAX {
            break;
        }
    }
    out
}

/// A kept file, read back.
#[derive(Default)]
pub struct Kept {
    /// The fgate that wrote it.
    pub pid: u32,
    /// Complete lines the command wrote in all.
    pub total: u64,
    /// The last of them.
    pub lines: Vec<String>,
    /// Lines still in progress.
    pub current: Vec<String>,
    /// What the output said of how far the command is; empty from an fgate that does not read it.
    pub progress: Progress,
    /// How long ago the file was written last: for that long the command has written nothing. Zero when read from
    /// a text alone.
    pub quiet: Duration,
}

impl Kept {
    fn parse(text: &str) -> Option<Kept> {
        let mut lines = text.lines();
        let mut header = lines.next()?.splitn(5, ' ');
        if header.next()? != HEADER {
            return None;
        }
        let pid = header.next()?.parse().ok()?;
        let total = header.next()?.parse().ok()?;
        let complete: usize = header.next()?.parse().ok()?;
        let progress = header.next().map(Progress::parse).unwrap_or_default();
        let all: Vec<String> = lines.map(str::to_string).collect();
        let complete = complete.min(all.len());
        Some(Kept {
            pid,
            total,
            current: all[complete..].to_vec(),
            lines: all[..complete].to_vec(),
            progress,
            quiet: Duration::ZERO,
        })
    }

    /// The newest `n` lines with something on them, oldest first, without the indent they share, for `fgate watch`.
    pub fn newest(&self, n: usize) -> Vec<&str> {
        let mut lines: Vec<&str> = self
            .current
            .iter()
            .chain(self.lines.iter().rev())
            .map(|l| l.trim_end())
            .filter(|l| !l.is_empty())
            .take(n)
            .collect();
        lines.reverse();
        let indent = lines
            .iter()
            .map(|l| l.len() - l.trim_start_matches(' ').len())
            .min()
            .unwrap_or(0);
        lines.iter().map(|l| &l[indent..]).collect()
    }

    /// The number of the first complete line here, counted from the command's first.
    pub fn first(&self) -> u64 {
        self.total.saturating_sub(self.lines.len() as u64)
    }
}

fn output_dir(config: &Config) -> PathBuf {
    config.dir.join("output")
}

fn slot_file(config: &Config, class: Class, slot: usize) -> PathBuf {
    output_dir(config).join(format!("{}-{slot}.txt", class.name()))
}

/// A whole output's file beside its last lines' file, for a slot or for a finished run.
fn log_beside(kept: &Path) -> PathBuf {
    kept.with_extension("log")
}

/// A command's whole output, read from its file as that grows: `fgate watch` scrolls through it.
pub struct Log {
    path: PathBuf,
    /// How far the file is read.
    at: u64,
    /// Whether the first line, which says whose output it is, has been passed.
    started: bool,
    /// The complete lines so far.
    pub lines: Vec<String>,
}

impl Log {
    /// The whole output the holder of a slot keeps, if it keeps one.
    pub fn of_slot(config: &Config, class: Class, slot: usize, holder: &Entry) -> Option<Log> {
        Log::open(
            log_beside(&slot_file(config, class, slot)),
            Some(holder.pid),
        )
    }

    /// The whole output kept of a finished run, if any is.
    pub fn of_run(run: &Run) -> Option<Log> {
        Log::open(log_beside(&run.path), None)
    }

    /// Opens a file that starts as a whole output's does, written by `pid` if one is given.
    fn open(path: PathBuf, pid: Option<u32>) -> Option<Log> {
        let mut first = Vec::new();
        File::open(&path)
            .ok()?
            .take(64)
            .read_to_end(&mut first)
            .ok()?;
        let first = String::from_utf8_lossy(&first);
        let mut header = first.lines().next()?.split(' ');
        if header.next()? != LOG_HEADER {
            return None;
        }
        let writer: u32 = header.next()?.parse().ok()?;
        if pid.is_some_and(|pid| pid != writer) {
            return None;
        }
        Some(Log {
            path,
            at: 0,
            started: false,
            lines: Vec::new(),
        })
    }

    /// Reads what the file has gained, up to its last complete line. Says whether lines came.
    pub fn read(&mut self) -> bool {
        let Ok(mut file) = File::open(&self.path) else {
            return false;
        };
        let mut bytes = Vec::new();
        if file.seek(SeekFrom::Start(self.at)).is_err() || file.read_to_end(&mut bytes).is_err() {
            return false;
        }
        let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
            return false;
        };
        let before = self.lines.len();
        for line in String::from_utf8_lossy(&bytes[..end]).split('\n') {
            if self.started {
                self.lines.push(line.to_string());
            }
            self.started = true;
        }
        self.at += end as u64 + 1;
        self.lines.len() > before
    }
}

fn runs_dir(config: &Config) -> PathBuf {
    output_dir(config).join("runs")
}

/// Writes a file whole, so a reader never sees half of it: a temporary file, then renamed over the old one.
fn replace(path: &Path, text: &str) {
    let fresh = path.with_extension("tmp");
    if fs::write(&fresh, text).is_ok() && fs::rename(&fresh, path).is_err() {
        let _ = fs::remove_file(&fresh);
    }
}

/// What the holder of a slot keeps of its output, if it keeps any.
pub fn kept(config: &Config, class: Class, slot: usize, holder: &Entry) -> Option<Kept> {
    let path = slot_file(config, class, slot);
    let text = fs::read_to_string(&path).ok()?;
    let mut kept = Kept::parse(&text).filter(|k| k.pid == holder.pid)?;
    // The file is written again only when the output changed.
    kept.quiet = fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .unwrap_or_default();
    Some(kept)
}

/// A gated command's output being kept.
pub struct Capture {
    path: PathBuf,
    runs: PathBuf,
    tail: Arc<Mutex<Tail>>,
    pumps: Vec<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    writer: Option<JoinHandle<()>>,
}

impl Capture {
    /// Readies `child` so its output can be kept: each of fgate's own streams that doesn't go to a terminal is
    /// passed on through fgate. None when the setting is off or both go to a terminal.
    pub fn prepare(
        config: &Config,
        class: Class,
        slot: usize,
        child: &mut Command,
    ) -> Option<Capture> {
        let out = !std::io::stdout().is_terminal();
        let err = !std::io::stderr().is_terminal();
        if config.capture == 0 || !(out || err) {
            return None;
        }
        if out {
            child.stdout(Stdio::piped());
        }
        if err {
            child.stderr(Stdio::piped());
        }
        // Python holds back its output in blocks when it isn't writing to a terminal; the lines should show as
        // they come.
        if std::env::var_os("PYTHONUNBUFFERED").is_none() {
            child.env("PYTHONUNBUFFERED", "1");
        }
        let path = slot_file(config, class, slot);
        let _ = fs::create_dir_all(runs_dir(config));
        Some(Capture {
            path,
            runs: runs_dir(config),
            tail: Arc::default(),
            pumps: Vec::new(),
            stop: Arc::default(),
            writer: None,
        })
    }

    /// The command has started: its output is passed on and its last lines kept.
    pub fn start(&mut self, child: &mut Child) {
        if let Some(from) = child.stdout.take() {
            self.pumps
                .push(pump(from, std::io::stdout, 0, self.tail.clone()));
        }
        if let Some(from) = child.stderr.take() {
            self.pumps
                .push(pump(from, std::io::stderr, 1, self.tail.clone()));
        }
        let (tail, path, stop) = (self.tail.clone(), self.path.clone(), self.stop.clone());
        if let Ok(mut t) = self.tail.lock() {
            t.log = LogFile::create(&log_beside(&path), LOG_BYTES);
            t.started = Some(Instant::now());
        }
        // Written at once, so `peek` and `watch` know the output is kept, then whenever it changed.
        replace(&path, &Tail::default().text(0));
        self.writer = Some(std::thread::spawn(move || {
            let mut last = Instant::now();
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
                if last.elapsed() < WRITE_EVERY {
                    continue;
                }
                last = Instant::now();
                let text = match tail.lock() {
                    Ok(mut t) if t.changed => {
                        t.changed = false;
                        t.flush_log();
                        t.text(KEEP_LINES)
                    }
                    _ => continue,
                };
                replace(&path, &text);
            }
        }));
    }

    /// The command has ended: waits a moment for the rest of its output, so it comes before fgate's own last words.
    pub fn drain(&mut self) {
        let until = Instant::now() + DRAIN;
        while self.pumps.iter().any(|p| !p.is_finished()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// What the output has said so far of how far the command is: its counts go into the run's history line.
    pub fn progress(&self) -> Progress {
        self.tail
            .lock()
            .map(|t| t.reader.progress.clone())
            .unwrap_or_default()
    }

    /// Keeps the run's last lines with how it ended, and clears the slot's file. Before the slot is given back, so
    /// `fgate peek` finds the run as soon as the slot is free.
    pub fn finish(mut self, done: &Done) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        let text = match self.tail.lock() {
            Ok(mut t) => {
                // Closed, so it can move to the run.
                t.flush_log();
                t.log = None;
                t.text(RUN_LINES)
            }
            Err(_) => return,
        };
        let ended_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let run = self.runs.join(run_name(ended_ms, std::process::id()));
        // The whole output first: whoever finds the run finds it there.
        let log = log_beside(&self.path);
        if fs::rename(&log, log_beside(&run)).is_err() {
            let _ = fs::remove_file(&log);
        }
        replace(&run, &format!("{}\n{text}", done.line()));
        let _ = fs::remove_file(&self.path);
        prune(&self.runs);
    }
}

/// For tests of what shows kept output: a slot's whole output on disk, as the fgate `pid` keeps it while it runs.
#[cfg(test)]
pub fn keep_whole(config: &Config, class: Class, slot: usize, pid: u32, lines: &[String]) {
    let path = log_beside(&slot_file(config, class, slot));
    fs::create_dir_all(output_dir(config)).unwrap();
    fs::write(
        path,
        format!(
            "{LOG_HEADER} {pid}
{}
",
            lines.join(
                "
"
            )
        ),
    )
    .unwrap();
}

/// For tests of what shows kept output: a finished run of the fgate `pid` on disk, with its last lines and, if
/// `whole`, all of them.
#[cfg(test)]
pub fn keep_run(config: &Config, done: &Done, pid: u32, lines: &[String], whole: bool) {
    let run = runs_dir(config).join(run_name(done.ended as u128 * 1000, pid));
    fs::create_dir_all(runs_dir(config)).unwrap();
    let last = &lines[lines.len().saturating_sub(RUN_LINES)..];
    let kept = format!(
        "{HEADER} {pid} {} {}
{}
",
        lines.len(),
        last.len(),
        last.join(
            "
"
        )
    );
    fs::write(
        &run,
        format!(
            "{}
{kept}",
            done.line()
        ),
    )
    .unwrap();
    if whole {
        fs::write(
            log_beside(&run),
            format!(
                "{LOG_HEADER} {pid}
{}
",
                lines.join(
                    "
"
                )
            ),
        )
        .unwrap();
    }
}

/// Passes what `from` writes on to fgate's own stream and into the tail. If nobody reads fgate's stream any more,
/// it stops, and the command finds its output closed, as it would have without fgate.
fn pump<R, W>(mut from: R, to: fn() -> W, stream: usize, tail: Arc<Mutex<Tail>>) -> JoinHandle<()>
where
    R: Read + Send + 'static,
    W: Write + 'static,
{
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 8192];
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            // A fresh handle each time: holding fgate's stderr would keep fgate's own messages out.
            let mut to = to();
            if to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err() {
                break;
            }
            if let Ok(mut t) = tail.lock() {
                t.feed(stream, &buf[..n]);
            }
        }
    })
}

/// A kept run's file name: when it ended, in milliseconds, then fgate's process id. Names sort oldest first; with
/// whole seconds, two runs ending in the same second sorted by process id, which Windows hands out in no order, so
/// `peek` could show the run before (the Windows smoke test's failure since 0.5.0). Older names in seconds, padded to
/// 12 digits, still sort among these by their leading digits.
fn run_name(ended_ms: u128, pid: u32) -> String {
    format!("{ended_ms:015}-{pid}.txt")
}

/// Keeps the newest `RUNS_KEPT` runs.
fn prune(runs: &Path) {
    let Ok(entries) = fs::read_dir(runs) else {
        return;
    };
    let mut names: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    names.sort();
    for old in names.iter().rev().skip(RUNS_KEPT) {
        let _ = fs::remove_file(old);
        let _ = fs::remove_file(log_beside(old));
    }
    // A whole output whose run an older fgate pruned, which knows nothing of it. One on its own for a moment
    // belongs to a run that is just being written.
    for log in fs::read_dir(runs).into_iter().flatten().flatten() {
        let log = log.path();
        let alone =
            log.extension().is_some_and(|e| e == "log") && !log.with_extension("txt").exists();
        let old = fs::metadata(&log)
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= LOG_ALONE));
        if alone && old {
            let _ = fs::remove_file(&log);
        }
    }
}

/// A finished run, as `output/runs/` keeps it.
pub struct Run {
    pub done: Done,
    pub kept: Kept,
    /// The file of its last lines; its whole output lies beside it.
    path: PathBuf,
}

/// The kept runs, newest first.
pub fn runs(config: &Config) -> Vec<Run> {
    runs_in(&runs_dir(config))
}

fn runs_in(dir: &Path) -> Vec<Run> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    names.sort();
    names
        .iter()
        .rev()
        .filter_map(|p| {
            let text = fs::read_to_string(p).ok()?;
            let (first, rest) = text.split_once('\n')?;
            Some(Run {
                done: Done::parse(first)?,
                kept: Kept::parse(rest)?,
                path: p.clone(),
            })
        })
        .collect()
}

/// A job holding a slot.
struct Running {
    class: Class,
    slot: usize,
    entry: Entry,
}

impl Running {
    /// How to ask for this job: its checkout's name, unless another running job has it too.
    fn ask(&self, all: &[Running]) -> String {
        let shared = all
            .iter()
            .filter(|r| r.entry.place.eq_ignore_ascii_case(&self.entry.place))
            .count()
            > 1;
        if shared {
            format!("fgate peek {} {}", self.class.name(), self.slot)
        } else {
            format!("fgate peek {}", self.entry.place)
        }
    }
}

fn running(config: &Config) -> Vec<Running> {
    CLASSES
        .iter()
        .flat_map(|&class| {
            gate::slots(config, class)
                .into_iter()
                .enumerate()
                .filter_map(move |(slot, e)| e.map(|entry| Running { class, slot, entry }))
        })
        .collect()
}

/// `fgate peek [name | class slot]`: follows a running job's output, or shows how a finished run ended.
pub fn peek(args: &[String]) -> ExitCode {
    let config = Config::load();
    let jobs = running(&config);
    let class_named = |name: &str| CLASSES.iter().copied().find(|c| c.name() == name);
    match args {
        [] => match jobs.len() {
            0 => match runs(&config).into_iter().next() {
                Some(run) => show_run(&run),
                None => fail("nothing is running, and no finished run has kept output yet"),
            },
            1 => follow(&config, &jobs[0]),
            _ => list("jobs are running", &jobs.iter().collect::<Vec<_>>(), &jobs),
        },
        [class, slot] if class_named(class.as_str()).is_some() => {
            let class = class_named(class.as_str());
            let job = slot.parse::<usize>().ok().and_then(|slot| {
                jobs.iter()
                    .find(|j| Some(j.class) == class && j.slot == slot)
            });
            match job {
                Some(job) => follow(&config, job),
                None => fail(&format!(
                    "{} slot {slot} is free",
                    class.map_or("?", Class::name)
                )),
            }
        }
        [name] => {
            let mine: Vec<&Running> = jobs
                .iter()
                .filter(|j| j.entry.place.eq_ignore_ascii_case(name))
                .collect();
            match mine.as_slice() {
                [job] => follow(&config, job),
                [] => match runs(&config)
                    .into_iter()
                    .find(|r| r.done.place.eq_ignore_ascii_case(name))
                {
                    Some(run) => show_run(&run),
                    None if jobs.is_empty() => {
                        fail(&format!("nothing from {name} is running or kept"))
                    }
                    None => list(
                        &format!("other jobs are running (nothing from {name})"),
                        &jobs.iter().collect::<Vec<_>>(),
                        &jobs,
                    ),
                },
                several => list(&format!("{name} runs several jobs"), several, &jobs),
            }
        }
        _ => fail(
            "use: fgate peek [name | class slot], for example `fgate peek geothermal` or `fgate peek gpu 1`",
        ),
    }
}

fn fail(why: &str) -> ExitCode {
    eprintln!("fgate peek: {why}");
    ExitCode::FAILURE
}

/// Several jobs could be meant: says how to ask for each.
fn list(what: &str, these: &[&Running], all: &[Running]) -> ExitCode {
    eprintln!("fgate peek: {} {what}; peek at one:", these.len());
    let asks: Vec<String> = these.iter().map(|j| j.ask(all)).collect();
    let wide = asks.iter().map(|a| a.chars().count()).max().unwrap_or(0);
    for (job, ask) in these.iter().zip(&asks) {
        eprintln!(
            "  {ask:<wide$}   {:<5} slot {}  {}",
            job.class.name(),
            job.slot,
            job.entry.command
        );
    }
    ExitCode::FAILURE
}

/// Prints a running job's output as it comes, until it ends (or Ctrl+C, or nobody reads any more).
fn follow(config: &Config, job: &Running) -> ExitCode {
    sys::catch_quit();
    match follow_to(&mut std::io::stdout(), config, job) {
        Ok(code) => code,
        // Whoever read along has gone (`fgate peek | head`).
        Err(_) => ExitCode::SUCCESS,
    }
}

fn follow_to(out: &mut impl Write, config: &Config, job: &Running) -> std::io::Result<ExitCode> {
    let e = &job.entry;
    writeln!(
        out,
        "── {} · {} slot {} · {} · running {}",
        e.place,
        job.class.name(),
        job.slot,
        e.command,
        gate::duration(e.age())
    )?;
    let mut seen: Option<u64> = None;
    loop {
        if QUIT.load(Ordering::SeqCst) {
            return Ok(ExitCode::SUCCESS);
        }
        let holder = gate::slots(config, job.class)
            .into_iter()
            .nth(job.slot)
            .flatten();
        if holder.as_ref().is_none_or(|h| h.pid != e.pid) {
            break;
        }
        match kept(config, job.class, job.slot, e) {
            Some(k) => print_new(out, &k, &mut seen)?,
            // A job that keeps output writes its file as it starts; one that hasn't after a moment keeps none.
            None if seen.is_none() && e.age() >= Duration::from_secs(3) => {
                return Ok(fail(
                    "this job keeps no output: its output goes to a terminal, capture = 0 in the settings, or it \
                     was started by an older fgate",
                ));
            }
            None => {}
        }
        std::thread::sleep(FOLLOW_EVERY);
    }
    // Ended: the rest, from the run it left.
    let run = runs(config)
        .into_iter()
        .find(|r| r.kept.pid == e.pid && r.done.ended >= e.since);
    match run {
        Some(run) => {
            print_new(out, &run.kept, &mut seen)?;
            for line in &run.kept.current {
                writeln!(out, "{line}")?;
            }
            writeln!(out, "── {}", ending(&run.done))?;
        }
        None => writeln!(out, "── ended")?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints the complete lines of `k` not printed yet.
fn print_new(out: &mut impl Write, k: &Kept, seen: &mut Option<u64>) -> std::io::Result<()> {
    let first = k.first();
    let from = seen.unwrap_or(first);
    if from < first {
        writeln!(out, "   … {} lines went by too fast to show", first - from)?;
    }
    for (i, line) in k.lines.iter().enumerate() {
        if first + i as u64 >= from {
            writeln!(out, "{line}")?;
        }
    }
    out.flush()?;
    *seen = Some(from.max(k.total));
    Ok(())
}

/// `ended after 1m08s · exit 101`.
fn ending(done: &Done) -> String {
    format!(
        "ended after {} · exit {}",
        gate::duration(done.ran),
        done.code
    )
}

/// Shows how a finished run ended, and its last lines.
fn show_run(run: &Run) -> ExitCode {
    let _ = show_run_to(&mut std::io::stdout(), run);
    ExitCode::SUCCESS
}

fn show_run_to(out: &mut impl Write, run: &Run) -> std::io::Result<()> {
    let d = &run.done;
    let ago = Duration::from_secs(gate::now().saturating_sub(d.ended));
    writeln!(
        out,
        "── {} · {} · {} · {} ago, {}",
        d.place,
        d.class,
        d.command,
        gate::duration(ago),
        ending(d)
    )?;
    if run.kept.lines.is_empty() && run.kept.current.is_empty() {
        writeln!(out, "(no output)")?;
    }
    for line in run.kept.lines.iter().chain(&run.kept.current) {
        writeln!(out, "{line}")?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_cleaned_for_showing() {
        assert_eq!(
            clean("\x1b[1m\x1b[32m   Compiling\x1b[0m fgate v0.5.0"),
            "   Compiling fgate v0.5.0"
        );
        assert_eq!(clean("progress 10%\rprogress 20%\r\n"), "progress 20%");
        assert_eq!(clean("windows line\r"), "windows line");
        assert_eq!(
            clean("\x1b]8;;http://x\x1b\\link\x1b]8;;\x07 done"),
            "link done"
        );
        assert_eq!(clean("a\tb\x08c"), "a    bc");
        assert_eq!(clean(&"x".repeat(900)).len(), LINE_MAX);
    }

    #[test]
    fn the_tail_keeps_the_last_lines_of_both_streams() {
        let mut t = Tail::default();
        t.feed(0, b"one\ntw");
        t.feed(1, b"err\n");
        t.feed(0, b"o\nthree");
        assert_eq!(Vec::from(t.lines.clone()), ["one", "err", "two"]);
        assert_eq!(t.total, 3);
        let k = Kept::parse(&t.text(2)).unwrap();
        assert_eq!((k.pid, k.total), (std::process::id(), 3));
        assert_eq!(k.lines, ["err", "two"]);
        assert_eq!(k.current, ["three"]);
        assert_eq!(k.first(), 1);
        assert_eq!(k.newest(1), ["three"]);
        assert_eq!(k.newest(3), ["err", "two", "three"]);
        assert!(k.newest(0).is_empty());

        for i in 0..KEEP_LINES + 10 {
            t.feed(1, format!("line {i}\n").as_bytes());
        }
        assert_eq!(t.lines.len(), KEEP_LINES);
        assert_eq!(t.total, 3 + KEEP_LINES as u64 + 10);
    }

    #[test]
    fn the_newest_lines_skip_empty_ones_and_lose_only_the_indent_they_share() {
        let mut t = Tail::default();
        t.feed(
            0,
            b"old\n   Compiling a\n\n    Finished b\n  \n     Running c\n",
        );
        let k = Kept::parse(&t.text(10)).unwrap();
        assert_eq!(k.newest(1), ["Running c"]);
        assert_eq!(k.newest(3), ["Compiling a", " Finished b", "  Running c"]);
        let none = Kept::parse(&Tail::default().text(10)).unwrap();
        assert!(none.newest(3).is_empty());
    }

    #[test]
    fn a_line_that_never_ends_keeps_its_newest_part() {
        let mut t = Tail::default();
        for i in 0..5000 {
            t.feed(0, format!("\rprogress {i}").as_bytes());
        }
        assert!(t.partial[0].len() <= 16 * 1024);
        let k = Kept::parse(&t.text(10)).unwrap();
        assert_eq!(k.newest(3), ["progress 4999"]);
    }

    #[test]
    fn peek_prints_only_new_lines() {
        let mut t = Tail::default();
        t.feed(0, b"a\nb\n");
        let mut seen = None;
        let mut out = Vec::new();
        let mut show = |t: &Tail, out: &mut Vec<u8>, keep| {
            print_new(out, &Kept::parse(&t.text(keep)).unwrap(), &mut seen).unwrap();
        };
        show(&t, &mut out, KEEP_LINES);
        t.feed(0, b"c\n");
        show(&t, &mut out, KEEP_LINES);
        assert_eq!(String::from_utf8(out).unwrap(), "a\nb\nc\n");
        // More came than one file keeps.
        for i in 0..5 {
            t.feed(0, format!("{i}\n").as_bytes());
        }
        let mut out = Vec::new();
        show(&t, &mut out, 2);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "   … 3 lines went by too fast to show\n3\n4\n"
        );
    }

    #[test]
    fn runs_are_kept_newest_first_and_pruned() {
        let dir = std::env::temp_dir().join(format!("fgate-runs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for ended in 0..RUNS_KEPT as u64 + 5 {
            let mut t = Tail::default();
            t.feed(1, format!("run {ended}\n").as_bytes());
            let done = Done {
                ended,
                class: "build".into(),
                place: if ended % 2 == 0 { "even" } else { "odd" }.into(),
                command: "cargo test".into(),
                ran: Duration::from_secs(3),
                waited: Duration::ZERO,
                peak: 0,
                code: 101,
                summary: Default::default(),
            };
            let name = format!("{ended:012}-1.txt");
            replace(
                &dir.join(name),
                &format!("{}\n{}", done.line(), t.text(RUN_LINES)),
            );
            prune(&dir);
        }
        let all = runs_in(&dir);
        assert_eq!(all.len(), RUNS_KEPT);
        assert_eq!(all[0].done.ended, RUNS_KEPT as u64 + 4);
        assert_eq!(all[0].kept.lines, [format!("run {}", RUNS_KEPT + 4)]);
        let even = all.iter().find(|r| r.done.place == "even").unwrap();
        assert_eq!(ending(&even.done), "ended after 3s · exit 101");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_whole_output_is_kept_in_a_file_and_read_as_it_grows() {
        let dir = std::env::temp_dir().join(format!("fgate-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("build-0.txt");
        let mut t = Tail {
            log: LogFile::create(&log_beside(&kept), 64),
            ..Tail::default()
        };
        // Its writer is this process, and no other.
        let path = log_beside(&kept);
        assert!(Log::open(path.clone(), Some(std::process::id() + 1)).is_none());
        let mut log = Log::open(path.clone(), Some(std::process::id())).unwrap();
        assert!(!log.read());

        t.feed(0, b"\x1b[32m   Compiling\x1b[0m a v1\nhalf a li");
        t.flush_log();
        assert!(log.read());
        assert_eq!(log.lines, ["   Compiling a v1"]);
        // Nothing new: nothing read, and a line still in progress is not in the file.
        assert!(!log.read());
        t.feed(0, b"ne\n");
        t.feed(1, b"error: no\n");
        t.flush_log();
        assert!(log.read());
        assert_eq!(log.lines, ["   Compiling a v1", "half a line", "error: no"]);

        // Past what is kept of one run, the file says so once and takes no more; the last lines go on.
        for i in 0..20 {
            t.feed(0, format!("line {i}\n").as_bytes());
        }
        t.flush_log();
        log.read();
        assert_eq!(log.lines.len(), 8);
        assert_eq!(log.lines[6], "line 3");
        assert!(log.lines[7].starts_with("… fgate kept no more"));
        assert_eq!(t.total, 23);

        // A file that is no whole output is not taken for one.
        fs::write(&kept, "fgate-output 1 0 0\n").unwrap();
        assert!(Log::open(kept, None).is_none());
        assert!(Log::open(dir.join("none.log"), None).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_takes_its_whole_output_along_and_loses_it_when_pruned() {
        let dir = std::env::temp_dir().join(format!("fgate-run-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("runs")).unwrap();
        let capture = Capture {
            path: dir.join("build-0.txt"),
            runs: dir.join("runs"),
            tail: Arc::default(),
            pumps: Vec::new(),
            stop: Arc::default(),
            writer: None,
        };
        {
            let mut t = capture.tail.lock().unwrap();
            t.log = LogFile::create(&log_beside(&capture.path), LOG_BYTES);
            for i in 0..RUN_LINES + 60 {
                t.feed(1, format!("line {i}\n").as_bytes());
            }
        }
        let done = Done {
            ended: 77,
            class: "build".into(),
            place: "hub".into(),
            command: "cargo test".into(),
            ran: Duration::from_secs(3),
            waited: Duration::ZERO,
            peak: 0,
            code: 0,
            summary: Default::default(),
        };
        let runs = capture.runs.clone();
        capture.finish(&done);
        assert!(!dir.join("build-0.log").exists());
        let all = runs_in(&runs);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kept.lines.len(), RUN_LINES);
        let mut log = Log::of_run(&all[0]).unwrap();
        assert!(log.read());
        assert_eq!(log.lines.len(), RUN_LINES + 60);
        assert_eq!(log.lines[0], "line 0");

        // Pruned with its run; and one whose run is gone is left over, but only once it is old.
        let (txt, alone) = (all[0].path.clone(), runs.join("000000000000001-9.log"));
        fs::write(&alone, "fgate-log 9\n").unwrap();
        for i in 0..RUNS_KEPT {
            replace(
                &runs.join(run_name(900_000_000_000_000 + i as u128, 1)),
                &format!("{}\n{}", done.line(), Tail::default().text(RUN_LINES)),
            );
        }
        prune(&runs);
        assert!(!txt.exists() && !log_beside(&txt).exists());
        assert!(alone.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_newest_run_comes_first_within_one_second() {
        let dir = std::env::temp_dir().join(format!("fgate-same-second-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // The older run had the larger process id, as Windows may hand out.
        for (ms, pid, command) in [
            (1_792_729_189_100u128, 9000, "older"),
            (1_792_729_189_700, 12, "newer"),
        ] {
            let done = Done {
                ended: (ms / 1000) as u64,
                class: "build".into(),
                place: "fgate".into(),
                command: command.into(),
                ran: Duration::ZERO,
                waited: Duration::ZERO,
                peak: 0,
                code: 0,
                summary: Default::default(),
            };
            replace(
                &dir.join(run_name(ms, pid)),
                &format!("{}\n{}", done.line(), Tail::default().text(RUN_LINES)),
            );
        }
        assert_eq!(runs_in(&dir)[0].done.command, "newer");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_kept_file_says_how_far_the_command_is_after_what_older_fgates_read() {
        let mut t = Tail::default();
        t.feed(
            0,
            b"running 2 tests\ntest a ... ok\ntest b - should panic ... FAILED\n",
        );
        let text = t.text(2);
        // An older fgate takes the first four fields of the first line, split at spaces, and no more.
        let header = text.lines().next().unwrap();
        let old: Vec<&str> = header.split(' ').take(4).collect();
        assert_eq!(old, [HEADER, &std::process::id().to_string(), "3", "2"]);
        let k = Kept::parse(&text).unwrap();
        assert_eq!((k.total, k.lines.len()), (3, 2));
        assert_eq!(
            (k.progress.tests, k.progress.passed, k.progress.failed),
            (2, 1, 1)
        );
        assert_eq!(k.progress.failed_names, ["b - should panic"]);
        assert_eq!(k.progress.marks, ".F");
        // And an older fgate's file, which says nothing of it, reads as before.
        let k = Kept::parse("fgate-output 7 1 1\nline\n").unwrap();
        assert!(k.progress.is_empty() && k.lines == ["line"]);
        // Output that says nothing leaves the first line as it was.
        t = Tail::default();
        t.feed(1, b"hello\n");
        assert_eq!(t.text(0), format!("{HEADER} {} 1 0\n", std::process::id()));
    }
}
