//! fgate's settings: one file per machine, so every agent counts the same slots. At night (local time) stricter
//! limits take over, so unattended agents can't run the machine out of memory. `SETTINGS` lists them with what
//! each is and the values it takes, for `fgate watch`, which shows the file's own values (`stored`) and writes
//! changed ones back into it (`store`).

use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Config {
    pub dir: PathBuf,
    /// Builds and test runs at once.
    pub build_slots: usize,
    /// GPU runs at once (games, renderers, screenshot scripts).
    pub gpu_slots: usize,
    /// Small commands at once that skip the line (`fgate --now`).
    pub now_slots: usize,
    /// The memory ceiling of each `fgate --now` command.
    pub now_mem_gb: u32,
    /// `CARGO_BUILD_JOBS` and `CMAKE_BUILD_PARALLEL_LEVEL` for a gated command that doesn't set its own.
    pub jobs: u32,
    /// Each gated command's share of all CPU threads, a hard ceiling (0 or 100: none).
    pub cpu_percent: u32,
    /// Each gated command's memory ceiling, everything it starts together (0: none).
    pub mem_gb: u32,
    /// A second command waits while less memory than this is free (at night, any command).
    pub min_free_gb: u32,
    /// The night's local hours, `from` until `until` (wrapping past midnight).
    pub night_from: u32,
    pub night_until: u32,
    pub night_build_slots: usize,
    pub night_mem_gb: u32,
    pub night_min_free_gb: u32,
    /// Whether the night limits are in force for this command.
    pub night: bool,
    /// Before a compiling cargo command into a shared target directory, clean the workspace's own packages there
    /// when another checkout built that profile last (`switch`; 0: off).
    pub switch_clean: u32,
    /// After a build into a shared target directory, copy the workspace's executables into the checkout's
    /// `target/fgate-bin/<profile>/` (`switch`; 0: off).
    pub keep_bins: u32,
    /// Keep the last lines of a gated command's output for `fgate peek` and `fgate watch`, when that output goes
    /// to a pipe or file rather than a terminal (`output`; 0: off).
    pub capture: u32,
    /// After this many minutes a solo run (`fgate --solo`) hands the machine back: it goes on, but others may run
    /// beside it again (0: never).
    pub solo_minutes: u32,
    /// Lines of each running job's newest output that `fgate watch` shows, fewer when the terminal is too short for
    /// them (0: none).
    pub watch_lines: usize,
}

/// How a setting's value reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unit {
    Count,
    Gb,
    Percent,
    /// An hour of the local clock.
    Hour,
    Minutes,
    /// 1 or 0.
    OnOff,
}

/// One setting: its name in the settings file, what it is, and the values it can take.
pub struct Setting {
    pub key: &'static str,
    pub what: &'static str,
    pub least: u32,
    pub most: u32,
    pub unit: Unit,
    /// What 0 means where that is not a number of something: `none`, `never`.
    pub zero: &'static str,
}

impl Setting {
    /// A value as it reads: `12 GB`, `40%`, `23:00`, `on`, `none`.
    pub fn show(&self, value: u32) -> String {
        if value == 0 && !self.zero.is_empty() {
            return self.zero.to_string();
        }
        match self.unit {
            Unit::Count => value.to_string(),
            Unit::Gb => format!("{value} GB"),
            Unit::Percent => format!("{value}%"),
            Unit::Hour => format!("{value}:00"),
            Unit::Minutes => format!("{value} min"),
            Unit::OnOff => if value == 0 { "off" } else { "on" }.to_string(),
        }
    }
}

const fn setting(
    key: &'static str,
    what: &'static str,
    (least, most): (u32, u32),
    unit: Unit,
    zero: &'static str,
) -> Setting {
    Setting {
        key,
        what,
        least,
        most,
        unit,
        zero,
    }
}

/// Every setting, in the order `fgate watch` lists them.
pub const SETTINGS: [Setting; 18] = [
    setting(
        "build_slots",
        "builds and test runs at once",
        (1, 16),
        Unit::Count,
        "",
    ),
    setting(
        "gpu_slots",
        "GPU runs at once: games, renderers, screenshot scripts",
        (1, 8),
        Unit::Count,
        "",
    ),
    setting(
        "now_slots",
        "small commands at once that skip the line (fgate --now)",
        (1, 32),
        Unit::Count,
        "",
    ),
    setting(
        "now_mem_gb",
        "memory ceiling of each fgate --now command",
        (0, 1024),
        Unit::Gb,
        "none",
    ),
    setting(
        "jobs",
        "compiler jobs of a cargo or cmake command that sets none itself",
        (1, 256),
        Unit::Count,
        "",
    ),
    setting(
        "cpu_percent",
        "each command's hard ceiling on all CPU threads together",
        (0, 100),
        Unit::Percent,
        "none",
    ),
    setting(
        "mem_gb",
        "each command's memory ceiling, everything it starts together",
        (0, 1024),
        Unit::Gb,
        "none",
    ),
    setting(
        "min_free_gb",
        "a second command waits while less memory than this is free",
        (0, 1024),
        Unit::Gb,
        "",
    ),
    setting(
        "night_from",
        "the night's limits hold from this hour of the local clock",
        (0, 24),
        Unit::Hour,
        "",
    ),
    setting(
        "night_until",
        "until this hour (the same hour as night_from: never)",
        (0, 24),
        Unit::Hour,
        "",
    ),
    setting(
        "night_build_slots",
        "builds and test runs at once, at night",
        (1, 16),
        Unit::Count,
        "",
    ),
    setting(
        "night_mem_gb",
        "each command's memory ceiling, at night",
        (0, 1024),
        Unit::Gb,
        "none",
    ),
    setting(
        "night_min_free_gb",
        "at night any command waits while less than this is free",
        (0, 1024),
        Unit::Gb,
        "",
    ),
    setting(
        "switch_clean",
        "clean a shared target folder of another checkout's builds first",
        (0, 1),
        Unit::OnOff,
        "",
    ),
    setting(
        "keep_bins",
        "copy a build's executables out of a shared target folder",
        (0, 1),
        Unit::OnOff,
        "",
    ),
    setting(
        "capture",
        "keep each command's output for fgate peek and fgate watch",
        (0, 1),
        Unit::OnOff,
        "",
    ),
    setting(
        "solo_minutes",
        "a solo run hands the machine back after this long",
        (0, 1440),
        Unit::Minutes,
        "never",
    ),
    setting(
        "watch_lines",
        "newest lines of each job's output that fgate watch shows",
        (0, 200),
        Unit::Count,
        "none",
    ),
];

impl Config {
    /// The settings as they are before the file and the environment say otherwise.
    pub fn defaults(dir: PathBuf) -> Config {
        let total_gb = (crate::sys::memory().0 as f64 / (1u64 << 30) as f64).round() as u32;
        Config {
            dir,
            build_slots: 1,
            gpu_slots: 1,
            now_slots: 4,
            now_mem_gb: 2,
            jobs: 6,
            cpu_percent: 40,
            mem_gb: (total_gb * 2 / 5).max(8),
            min_free_gb: 6,
            night_from: 23,
            night_until: 7,
            night_build_slots: 1,
            night_mem_gb: 10,
            night_min_free_gb: 8,
            night: false,
            switch_clean: 1,
            keep_bins: 1,
            capture: 1,
            solo_minutes: 10,
            watch_lines: 3,
        }
    }

    pub fn load() -> Config {
        let dir = std::env::var_os("FGATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(crate::sys::settings_dir);
        let mut c = Config::defaults(dir);
        let file = c.file();
        match std::fs::read_to_string(&file) {
            Ok(text) => {
                c.take(&text);
                let mut more = String::new();
                if !text.contains("night_from") {
                    more += &c.night_text();
                }
                if !text.contains("now_slots") {
                    more += &c.now_text();
                }
                if !text.contains("switch_clean") {
                    more += &c.switch_text();
                }
                if !text.contains("keep_bins") {
                    more += &c.keep_text();
                }
                if !text.contains("capture") {
                    more += &c.capture_text();
                }
                if !text.contains("solo_minutes") {
                    more += &c.solo_text();
                }
                if !text.contains("watch_lines") {
                    more += &c.watch_text();
                }
                if !more.is_empty() {
                    let gap = if text.ends_with('\n') { "" } else { "\n" };
                    let _ = std::fs::write(&file, format!("{text}{gap}{more}"));
                }
            }
            Err(_) => c.write_default(&file),
        }
        for key in SETTINGS.iter().map(|s| s.key) {
            if let Ok(value) = std::env::var(format!("FGATE_{}", key.to_uppercase())) {
                c.set(key, &value);
            }
        }
        c.night = is_night(crate::sys::local_hour(), c.night_from, c.night_until);
        if c.night {
            c.build_slots = c.night_build_slots;
            c.mem_gb = c.night_mem_gb;
            c.min_free_gb = c.night_min_free_gb;
        }
        c.build_slots = c.build_slots.max(1);
        c.gpu_slots = c.gpu_slots.max(1);
        c.now_slots = c.now_slots.max(1);
        c
    }

    /// The settings as the file in `dir` has them over the defaults: without the night's limits taking over,
    /// without what the environment says, and without writing anything. What `fgate watch` shows and changes.
    pub fn stored(dir: PathBuf) -> Config {
        let mut c = Config::defaults(dir);
        if let Ok(text) = std::fs::read_to_string(c.file()) {
            c.take(&text);
        }
        c
    }

    /// Takes every `key = value` line of the settings file's text.
    fn take(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some((key, value)) = line.split_once('=') {
                self.set(key.trim(), value.trim());
            }
        }
    }

    /// A setting's value by its name in the file (0 for a name that is none).
    pub fn get(&self, key: &str) -> u32 {
        match key {
            "build_slots" => self.build_slots as u32,
            "gpu_slots" => self.gpu_slots as u32,
            "now_slots" => self.now_slots as u32,
            "now_mem_gb" => self.now_mem_gb,
            "jobs" => self.jobs,
            "cpu_percent" => self.cpu_percent,
            "mem_gb" => self.mem_gb,
            "min_free_gb" => self.min_free_gb,
            "night_from" => self.night_from,
            "night_until" => self.night_until,
            "night_build_slots" => self.night_build_slots as u32,
            "night_mem_gb" => self.night_mem_gb,
            "night_min_free_gb" => self.night_min_free_gb,
            "switch_clean" => self.switch_clean,
            "keep_bins" => self.keep_bins,
            "capture" => self.capture,
            "solo_minutes" => self.solo_minutes,
            "watch_lines" => self.watch_lines as u32,
            _ => 0,
        }
    }

    /// Writes new values for some settings into the file, which keeps everything else it has: its comments, its
    /// order, the settings not named. Written whole under another name first, so no fgate ever reads half of it.
    pub fn store(&self, changes: &[(&str, u32)]) -> std::io::Result<()> {
        let file = self.file();
        if !file.exists() {
            Config::defaults(self.dir.clone()).write_default(&file);
        }
        let text = std::fs::read_to_string(&file)?;
        let temp = file.with_extension(format!("txt.{}", std::process::id()));
        std::fs::write(&temp, with_changes(&text, changes))?;
        std::fs::rename(&temp, &file).inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })
    }

    /// The memory ceiling of each command of `class`, in GB (0: none).
    pub fn mem_gb_for(&self, class: crate::gate::Class) -> u32 {
        match class {
            crate::gate::Class::Now => self.now_mem_gb,
            _ => self.mem_gb,
        }
    }

    pub fn file(&self) -> PathBuf {
        self.dir.join("config.txt")
    }

    fn set(&mut self, key: &str, value: &str) {
        let Ok(n) = value.parse::<u32>() else {
            warn(&format!(
                "ignoring setting {key} = {value} (not a whole number)"
            ));
            return;
        };
        match key {
            "build_slots" => self.build_slots = n as usize,
            "gpu_slots" => self.gpu_slots = n as usize,
            "now_slots" => self.now_slots = n as usize,
            "now_mem_gb" => self.now_mem_gb = n,
            "jobs" => self.jobs = n.max(1),
            "cpu_percent" => self.cpu_percent = n.min(100),
            "mem_gb" => self.mem_gb = n,
            "min_free_gb" => self.min_free_gb = n,
            "night_from" => self.night_from = n.min(24),
            "night_until" => self.night_until = n.min(24),
            "night_build_slots" => self.night_build_slots = n as usize,
            "night_mem_gb" => self.night_mem_gb = n,
            "night_min_free_gb" => self.night_min_free_gb = n,
            "switch_clean" => self.switch_clean = n.min(1),
            "keep_bins" => self.keep_bins = n.min(1),
            "capture" => self.capture = n.min(1),
            "solo_minutes" => self.solo_minutes = n,
            "watch_lines" => self.watch_lines = n as usize,
            // A setting from a newer fgate, or a typo.
            _ => warn(&format!("unknown setting {key}")),
        }
    }

    fn night_text(&self) -> String {
        format!(
            "# Night limits, local hours night_from until night_until (0 and 24: always). At night a command\n\
             # also waits for free memory when it would run alone, so unattended agents can't run out of memory.\n\
             night_from = {}\n\
             night_until = {}\n\
             night_build_slots = {}\n\
             night_mem_gb = {}\n\
             night_min_free_gb = {}\n",
            self.night_from,
            self.night_until,
            self.night_build_slots,
            self.night_mem_gb,
            self.night_min_free_gb
        )
    }

    fn now_text(&self) -> String {
        format!(
            "# Small commands that skip the line (`fgate --now`): how many at once, and each one's memory ceiling\n\
             # in GB. One that needs more is stopped by the ceiling and belongs in the line.\n\
             now_slots = {}\n\
             now_mem_gb = {}\n",
            self.now_slots, self.now_mem_gb
        )
    }

    fn switch_text(&self) -> String {
        format!(
            "# Checkouts sharing one cargo target directory (CARGO_TARGET_DIR): before a build, clean this workspace's\n\
             # own packages there when another checkout built that profile last, so cargo never reuses its crates\n\
             # (1 = on, 0 = off):\n\
             switch_clean = {}\n",
            self.switch_clean
        )
    }

    fn keep_text(&self) -> String {
        format!(
            "# After a build into a shared target directory, copy this workspace's executables into the checkout,\n\
             # target/fgate-bin/<profile>/, where the next checkout's clean can't delete them (1 = on, 0 = off):\n\
             keep_bins = {}\n",
            self.keep_bins
        )
    }

    fn capture_text(&self) -> String {
        format!(
            "# Keep the last lines of each gated command's output, for `fgate peek` and `fgate watch`, when it goes to\n\
             # a pipe or file (an agent's shell) rather than a terminal (1 = on, 0 = off):\n\
             capture = {}\n",
            self.capture
        )
    }

    fn solo_text(&self) -> String {
        format!(
            "# A solo run (`fgate --solo`, such as a performance measurement) has the machine to itself: nothing else\n\
             # starts while it runs. After this many minutes it hands the machine back and others run beside it\n\
             # (0 = never):\n\
             solo_minutes = {}\n",
            self.solo_minutes
        )
    }

    fn watch_text(&self) -> String {
        format!(
            "# How many of the newest lines of each running job's output `fgate watch` shows, fewer when the terminal\n\
             # is too short for them (0 = none):\n\
             watch_lines = {}\n",
            self.watch_lines
        )
    }

    fn write_default(&self, file: &Path) {
        let text = format!(
            "# fgate settings for this machine (https://github.com/alexander-frase/fgate). Every agent reads this file,\n\
             # so all count the same slots.\n\
             # Builds and test runs at once:\n\
             build_slots = {}\n\
             # GPU runs at once (games, renderers, screenshot scripts):\n\
             gpu_slots = {}\n\
             # Compiler jobs for each gated cargo or cmake command (CARGO_BUILD_JOBS, CMAKE_BUILD_PARALLEL_LEVEL) unless it sets its own:\n\
             jobs = {}\n\
             # Each gated command's hard CPU ceiling, percent of all threads (0 = none):\n\
             cpu_percent = {}\n\
             # Each gated command's memory ceiling in GB, everything it starts together (0 = none):\n\
             mem_gb = {}\n\
             # A second command waits while less than this many GB are free:\n\
             min_free_gb = {}\n{}{}{}{}{}{}{}",
            self.build_slots,
            self.gpu_slots,
            self.jobs,
            self.cpu_percent,
            self.mem_gb,
            self.min_free_gb,
            self.night_text(),
            self.now_text(),
            self.switch_text(),
            self.keep_text(),
            self.capture_text(),
            self.solo_text(),
            self.watch_text()
        );
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(file, text);
    }
}

/// A settings file's text with new values for some settings: each one's line gets its value and keeps what stands
/// around it, also a comment after it; a setting the text does not have is added at the end.
fn with_changes(text: &str, changes: &[(&str, u32)]) -> String {
    let mut out = String::new();
    let mut found = vec![false; changes.len()];
    for line in text.split_inclusive('\n') {
        let code = line.split('#').next().unwrap_or("");
        let change = code.split_once('=').and_then(|(key, _)| {
            let at = changes.iter().position(|(k, _)| *k == key.trim())?;
            Some((at, key.len() + 1))
        });
        let Some((at, after_equals)) = change else {
            out += line;
            continue;
        };
        found[at] = true;
        // The value: what stands after the `=` and the spaces behind it, up to a space, a comment or the line's end.
        let rest = &line[after_equals..];
        let from = after_equals + rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let len = line[from..]
            .find(|c: char| c.is_whitespace() || c == '#')
            .unwrap_or(line.len() - from);
        out += &line[..from];
        out += &changes[at].1.to_string();
        out += &line[from + len..];
    }
    for ((key, value), _) in changes.iter().zip(&found).filter(|(_, found)| !**found) {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out += &format!("{key} = {value}\n");
    }
    out
}

/// Says something about the settings once per run: `watch` and waiting commands read them again and again, and
/// `watch` would otherwise write over its own screen.
fn warn(text: &str) {
    static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    if let Ok(mut said) = SAID.lock() {
        if !said.iter().any(|s| s == text) {
            eprintln!("fgate: {text}");
            said.push(text.to_string());
        }
    }
}

/// Whether `hour` falls in the night `from`..`until`, which may wrap past midnight.
fn is_night(hour: u32, from: u32, until: u32) -> bool {
    if from == until {
        false
    } else if from < until {
        (from..until).contains(&hour)
    } else {
        hour >= from || hour < until
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_hours_wrap_past_midnight() {
        assert!(is_night(23, 23, 7) && is_night(0, 23, 7) && is_night(6, 23, 7));
        assert!(!is_night(7, 23, 7) && !is_night(22, 23, 7) && !is_night(12, 23, 7));
        assert!(is_night(12, 0, 24) && !is_night(5, 5, 5));
    }

    #[test]
    fn changes_go_into_the_file_and_leave_the_rest_as_it_is() {
        let text = "# fgate settings\r\n\
                    build_slots = 1\r\n\
                    # Memory:\n\
                    mem_gb=25   # of 64\n\
                    \tjobs =6\n\
                    # cpu_percent = 10 was too little\n\
                    cpu_percent = 40";
        let changed = with_changes(
            text,
            &[
                ("build_slots", 3),
                ("mem_gb", 30),
                ("jobs", 12),
                ("cpu_percent", 55),
                ("watch_lines", 5),
            ],
        );
        assert_eq!(
            changed,
            "# fgate settings\r\n\
             build_slots = 3\r\n\
             # Memory:\n\
             mem_gb=30   # of 64\n\
             \tjobs =12\n\
             # cpu_percent = 10 was too little\n\
             cpu_percent = 55\n\
             watch_lines = 5\n"
        );
        assert_eq!(with_changes(text, &[]), text);
        assert_eq!(with_changes("", &[("jobs", 2)]), "jobs = 2\n");
        // A value that is missing gets one.
        assert_eq!(
            with_changes("jobs =\nmem_gb = # none\n", &[("jobs", 2), ("mem_gb", 8)]),
            "jobs =2\nmem_gb = 8# none\n"
        );
    }

    #[test]
    fn stored_settings_are_the_files_own_and_saving_keeps_its_comments() {
        let dir = std::env::temp_dir().join(format!("fgate-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Without a file: the defaults, and nothing written.
        let c = Config::stored(dir.clone());
        assert_eq!((c.build_slots, c.night_build_slots, c.night), (1, 1, false));
        assert!(!c.file().exists());
        // Saving writes the file with its comments first, then the change.
        c.store(&[("build_slots", 3), ("night_from", 22)]).unwrap();
        let text = std::fs::read_to_string(c.file()).unwrap();
        assert!(
            text.contains("# Builds and test runs at once:\nbuild_slots = 3\n"),
            "{text}"
        );
        assert!(text.contains("night_from = 22\n") && text.contains("night_until = 7\n"));
        let c = Config::stored(dir.clone());
        assert_eq!(
            (c.get("build_slots"), c.get("night_from"), c.get("jobs")),
            (3, 22, 6)
        );
        assert_eq!(c.get("no such setting"), 0);
        // Every setting has a place in the table, a value to read, and bounds its default lies in.
        let defaults = Config::defaults(dir.clone());
        for s in &SETTINGS {
            let value = defaults.get(s.key);
            assert!((s.least..=s.most).contains(&value), "{}", s.key);
            let mut c = Config::defaults(dir.clone());
            c.set(s.key, &s.most.to_string());
            assert_eq!(c.get(s.key), s.most, "{}", s.key);
        }
        let of = |key: &str| SETTINGS.iter().find(|s| s.key == key).unwrap();
        assert_eq!(of("mem_gb").show(25), "25 GB");
        assert_eq!(of("mem_gb").show(0), "none");
        assert_eq!(of("min_free_gb").show(0), "0 GB");
        assert_eq!(of("capture").show(1), "on");
        assert_eq!(of("capture").show(0), "off");
        assert_eq!(of("night_from").show(23), "23:00");
        assert_eq!(of("solo_minutes").show(0), "never");
        assert_eq!(of("cpu_percent").show(40), "40%");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
