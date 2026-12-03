//! What a build's or a test run's output says, as far as fgate can tell from the shape of its lines: cargo's status
//! lines, the compiler's errors and warnings, each test's result (libtest, cargo-nextest, ctest), a build tool's
//! steps (ninja, CMake). `fgate watch` colours a log by it (`kind`) and jumps from one error to the next; and a
//! `Reader` counts as the lines come, so the view can show how far a job is and a run's history line what failed
//! (`Progress`). It goes by the output alone, not by the command: a script that runs cargo is read the same way.

/// What one line of output is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A compiler error, or a build tool saying what failed.
    Error,
    Warning,
    /// A test that failed, or where its output starts.
    Failed,
    /// A test that passed.
    Passed,
    /// A test left out.
    Ignored,
    /// A build tool saying what it does now: `Compiling …`, `Running …`, `[12/345] …`.
    Step,
    Other,
}

impl Kind {
    /// Whether the line says something went wrong: where `fgate watch` stops when asked for the next error.
    pub fn is_trouble(self) -> bool {
        matches!(self, Kind::Error | Kind::Failed)
    }
}

/// cargo's status words, which it sets right-aligned before what they are about.
const STEPS: [&str; 18] = [
    "Compiling",
    "Checking",
    "Documenting",
    "Building",
    "Finished",
    "Running",
    "Doc-tests",
    "Fresh",
    "Downloading",
    "Downloaded",
    "Updating",
    "Locking",
    "Installing",
    "Packaging",
    "Verifying",
    "Uploading",
    "Starting",
    "Summary",
];

/// What a line of output is, by its shape.
pub fn kind(line: &str) -> Kind {
    let text = line.trim_start();
    // `error: …`, `error[E0308]: …`; not a word that merely starts so.
    let said = |word: &str| {
        text.strip_prefix(word)
            .is_some_and(|rest| rest.starts_with(':') || rest.starts_with('['))
    };
    if said("error") || text.starts_with("FAILED: ") || text.starts_with("ninja: build stopped") {
        return Kind::Error;
    }
    if said("warning") {
        return Kind::Warning;
    }
    if let Some(test) = text.strip_prefix("test ") {
        // libtest: `test name ... ok`, `... FAILED`, `... ignored, reason`, `... bench: 12 ns/iter`.
        if let Some((_, result)) = test.rsplit_once(" ... ") {
            return match result.split([' ', ',']).next().unwrap_or("") {
                "ok" | "bench:" => Kind::Passed,
                "FAILED" => Kind::Failed,
                "ignored" => Kind::Ignored,
                _ => Kind::Other,
            };
        }
        if test.starts_with("result: ok") {
            return Kind::Passed;
        }
        if test.starts_with("result: FAILED") {
            return Kind::Failed;
        }
    }
    // Where a failed test's own output starts, and a panic's first line.
    if (text.starts_with("---- ") && text.ends_with(" ----"))
        || (text.starts_with("thread '") && text.contains(" panicked at "))
    {
        return Kind::Failed;
    }
    // cargo-nextest: `PASS [   0.012s] crate test`, `FAIL [ … ]`, `TRY 2 FAIL [ … ]`.
    if let Some((status, _)) = text.split_once(" [") {
        if status.len() <= 16 && text.contains("s] ") {
            let last = status.rsplit(' ').next().unwrap_or("");
            match last {
                "PASS" | "TIMEOUT-PASS" => return Kind::Passed,
                "FAIL" | "TIMEOUT" | "SIGSEGV" | "ABORT" | "LEAK" | "SIGABRT" => {
                    return Kind::Failed;
                }
                "SKIP" => return Kind::Ignored,
                _ => {}
            }
        }
    }
    // ctest: `1/5 Test #1: name ......   Passed    0.01 sec`, `...***Failed`.
    if text.contains(" Test ") && text.contains('#') {
        if text.contains("***") {
            return Kind::Failed;
        }
        if text.contains("   Passed ") {
            return Kind::Passed;
        }
    }
    let first = text.split(' ').next().unwrap_or("");
    if (line.starts_with(' ') && STEPS.contains(&first)) || counts(text).is_some() {
        return Kind::Step;
    }
    Kind::Other
}

/// The step a build tool says it is at, and of how many: ninja's `[12/345] …`, or of a hundred for CMake's
/// `[ 12%] …`.
pub fn counts(text: &str) -> Option<(u32, u32)> {
    let inside = text.strip_prefix('[')?.split_once(']')?.0;
    if let Some(percent) = inside.strip_suffix('%') {
        let n: u32 = percent.trim().parse().ok()?;
        return (n <= 100).then_some((n, 100));
    }
    let (at, of) = inside.split_once('/')?;
    let (at, of): (u32, u32) = (at.trim().parse().ok()?, of.trim().parse().ok()?);
    (at <= of && of > 0).then_some((at, of))
}

/// How many test marks and failed tests' names are kept of one command: enough to draw and to list.
const MARKS: usize = 4000;
const NAMES: usize = 20;
const NAME_MAX: usize = 120;

/// How far a build or a test run has got, as far as its output said so: what cargo compiled, what the compiler
/// complained of, which tests ran and how they ended. Empty for a command whose output says nothing of the kind.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Progress {
    /// Crates cargo has compiled, checked or documented, and the newest of them.
    pub crates: u32,
    pub newest: String,
    pub warnings: u32,
    pub errors: u32,
    /// Tests announced (`running 809 tests`), and how those that ran ended.
    pub tests: u32,
    pub passed: u32,
    pub failed: u32,
    pub ignored: u32,
    /// The first failed tests, by name.
    pub failed_names: Vec<String>,
    /// One mark for each of the first tests, in the order they ended: `.` passed, `F` failed, `i` left out.
    pub marks: String,
    /// The step a build tool said it is at, and of how many (ninja, CMake).
    pub step: Option<(u32, u32)>,
    /// Seconds from the command's start at which it began to compile, and to test.
    pub compiling_from: Option<u32>,
    pub testing_from: Option<u32>,
    /// The command did not end by itself: it was ended from `fgate watch`.
    pub stopped: bool,
}

impl Progress {
    pub fn is_empty(&self) -> bool {
        *self == Progress::default()
    }

    /// Tests that have ended.
    pub fn ran(&self) -> u32 {
        self.passed + self.failed + self.ignored
    }

    /// Tests there are in all, as far as known.
    pub fn expected(&self) -> u32 {
        self.tests.max(self.ran())
    }

    /// What went wrong, in a few words: `1 of 809 failed`, `2 errors`. None when nothing did.
    pub fn trouble(&self) -> Option<String> {
        if self.failed > 0 {
            Some(format!("{} of {} failed", self.failed, self.expected()))
        } else if self.errors > 0 {
            Some(many(self.errors, "error"))
        } else {
            None
        }
    }

    /// As JSON on one line, to keep in a file: with the names and marks if `whole`, else the counts only. Empty
    /// when there is nothing to say.
    pub fn json(&self, whole: bool) -> String {
        let mut map = serde_json::Map::new();
        let counts = [
            ("c", self.crates),
            ("w", self.warnings),
            ("e", self.errors),
            ("t", self.tests),
            ("p", self.passed),
            ("f", self.failed),
            ("i", self.ignored),
        ];
        for (key, n) in counts {
            if n > 0 {
                map.insert(key.into(), n.into());
            }
        }
        if self.stopped {
            map.insert("k".into(), true.into());
        }
        if whole {
            if !self.newest.is_empty() {
                map.insert("n".into(), self.newest.clone().into());
            }
            if !self.failed_names.is_empty() {
                map.insert("x".into(), self.failed_names.clone().into());
            }
            if !self.marks.is_empty() {
                map.insert("m".into(), self.marks.clone().into());
            }
            if let Some((at, of)) = self.step {
                map.insert("s".into(), vec![at, of].into());
            }
            if let Some(secs) = self.compiling_from {
                map.insert("cf".into(), secs.into());
            }
            if let Some(secs) = self.testing_from {
                map.insert("tf".into(), secs.into());
            }
        }
        if map.is_empty() {
            return String::new();
        }
        serde_json::Value::Object(map).to_string()
    }

    /// What `json` wrote; whatever is missing or not understood counts as not said.
    pub fn parse(json: &str) -> Progress {
        let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        let n = |key: &str| value[key].as_u64().map(|n| n as u32);
        let text = |key: &str| value[key].as_str().unwrap_or("").to_string();
        let step = value["s"]
            .as_array()
            .and_then(|s| Some((s.first()?.as_u64()? as u32, s.get(1)?.as_u64()? as u32)));
        Progress {
            crates: n("c").unwrap_or(0),
            newest: text("n"),
            warnings: n("w").unwrap_or(0),
            errors: n("e").unwrap_or(0),
            tests: n("t").unwrap_or(0),
            passed: n("p").unwrap_or(0),
            failed: n("f").unwrap_or(0),
            ignored: n("i").unwrap_or(0),
            failed_names: value["x"]
                .as_array()
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|name| name.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            marks: text("m"),
            step,
            compiling_from: n("cf"),
            testing_from: n("tf"),
            stopped: value["k"].as_bool().unwrap_or(false),
        }
    }
}

/// `1 error`, `2 errors`.
pub fn many(n: u32, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Reads a command's output line by line, as it comes, into a `Progress`.
#[derive(Default)]
pub struct Reader {
    pub progress: Progress,
    /// The tests announced, passed, failed and left out before the test binary that runs now began: its last line
    /// says its own counts for certain, also when its tests' lines ran into each other.
    before: (u32, u32, u32, u32),
    /// The tests announced before ctest began.
    before_ctest: Option<u32>,
}

impl Reader {
    /// Takes one complete line, `secs` seconds after the command started.
    pub fn line(&mut self, line: &str, secs: u32) {
        let text = line.trim_start();
        let first = text.split(' ').next().unwrap_or("");
        let p = &mut self.progress;
        if line.starts_with(' ') && matches!(first, "Compiling" | "Checking" | "Documenting") {
            p.crates += 1;
            p.newest = text.split(' ').nth(1).unwrap_or("").to_string();
            p.compiling_from.get_or_insert(secs);
            return;
        }
        if let Some(step) = counts(text) {
            p.step = Some(step);
            p.compiling_from.get_or_insert(secs);
            return;
        }

        // libtest: `running 809 tests`, a line for each test, then `test result: …` with the counts.
        let announced = text
            .strip_prefix("running ")
            .and_then(|rest| rest.strip_suffix(" tests").or(rest.strip_suffix(" test")))
            .and_then(|n| n.parse::<u32>().ok());
        if let Some(n) = announced {
            self.begin(n, secs);
            return;
        }
        if let Some(test) = text.strip_prefix("test ") {
            if let Some(result) = test.strip_prefix("result: ") {
                let count = |word: &str| {
                    result
                        .split([';', '.'])
                        .find_map(|part| part.trim().strip_suffix(word)?.trim().parse::<u32>().ok())
                        .unwrap_or(0)
                };
                let passed = count(" passed") + count(" measured");
                self.settle(passed, count(" failed"), count(" ignored"));
            } else if let Some((name, result)) = test.rsplit_once(" ... ") {
                match result.split([' ', ',']).next().unwrap_or("") {
                    "ok" | "bench:" => self.ended('.', name),
                    "FAILED" => self.ended('F', name),
                    "ignored" => self.ended('i', name),
                    _ => {}
                }
            }
            return;
        }

        // cargo-nextest: `Starting 14 tests across 3 binaries`, a line for each test, then `Summary […] …`.
        if line.starts_with(' ') && first == "Starting" && text.contains(" test") {
            if let Some(n) = text.split(' ').nth(1).and_then(|n| n.parse().ok()) {
                self.begin(n, secs);
            }
            return;
        }
        if line.starts_with(' ') && first == "Summary" {
            if let Some((_, said)) = text.split_once(" run: ") {
                let count = |word: &str| {
                    said.split(", ")
                        .find_map(|part| {
                            let (n, what) = part.split_once(' ')?;
                            what.starts_with(word).then(|| n.parse::<u32>().ok())?
                        })
                        .unwrap_or(0)
                };
                let failed = count("failed") + count("timed out") + count("exec failed");
                self.settle(count("passed"), failed, count("skipped"));
            }
            return;
        }
        if let Some((status, rest)) = text.split_once(" [") {
            // A try that failed is not the test's end: it runs again.
            if status.len() <= 16 && !status.starts_with("TRY ") {
                if let Some((_, name)) = rest.split_once("s] ") {
                    let name = match name.trim_start().strip_prefix('(') {
                        Some(counted) => counted.split_once(") ").map_or("", |(_, name)| name),
                        None => name,
                    };
                    match status {
                        "PASS" | "FLAKY" => return self.ended('.', name.trim()),
                        "FAIL" | "TIMEOUT" | "SIGSEGV" | "SIGABRT" | "ABORT" | "LEAK-FAIL" => {
                            return self.ended('F', name.trim());
                        }
                        "SKIP" => return self.ended('i', name.trim()),
                        _ => {}
                    }
                }
            }
        }

        // ctest: `1/5 Test #1: name ......   Passed    0.01 sec`.
        if let Some((count, test)) = text.split_once(" Test ") {
            let of = count.split_once('/').and_then(|(at, of)| {
                Some((at.trim().parse::<u32>().ok()?, of.parse::<u32>().ok()?))
            });
            if let (Some((_, of)), true) = (of, test.trim_start().starts_with('#')) {
                let name = test
                    .split_once(": ")
                    .map_or("", |(_, rest)| rest.split(' ').next().unwrap_or(""));
                let p = &mut self.progress;
                let before = *self.before_ctest.get_or_insert(p.tests);
                p.tests = before + of;
                p.testing_from.get_or_insert(secs);
                if test.contains("***Not Run") || test.contains("***Skipped") {
                    self.ended('i', name);
                } else if test.contains("***") {
                    self.ended('F', name);
                } else if test.contains("   Passed ") {
                    self.ended('.', name);
                }
                return;
            }
        }

        let p = &mut self.progress;
        match kind(line) {
            // Not the lines that only sum up what was said before them.
            Kind::Warning => {
                let sums_up =
                    text.contains(") generated ") || text.starts_with("warning: build failed");
                p.warnings += !sums_up as u32;
            }
            Kind::Error => {
                let sums_up = [
                    "error: could not compile",
                    "error: aborting due to",
                    "error: test failed",
                    "error: process didn't exit",
                    "error: build failed",
                    "ninja: build stopped",
                ]
                .iter()
                .any(|start| text.starts_with(start))
                    || (text.starts_with("error: ")
                        && text.contains(" failed")
                        && text.contains("target"));
                p.errors += !sums_up as u32;
            }
            _ => {}
        }
    }

    /// Tests are announced: `n` more.
    fn begin(&mut self, n: u32, secs: u32) {
        let p = &mut self.progress;
        self.before = (p.tests, p.passed, p.failed, p.ignored);
        p.tests += n;
        p.testing_from.get_or_insert(secs);
    }

    /// A test ended.
    fn ended(&mut self, mark: char, name: &str) {
        let p = &mut self.progress;
        match mark {
            '.' => p.passed += 1,
            'i' => p.ignored += 1,
            _ => {
                p.failed += 1;
                if p.failed_names.len() < NAMES {
                    p.failed_names.push(name.chars().take(NAME_MAX).collect());
                }
            }
        }
        if p.marks.len() < MARKS {
            p.marks.push(mark);
        }
    }

    /// The tests announced last are over, and their runner says how they ended.
    fn settle(&mut self, passed: u32, failed: u32, ignored: u32) {
        let p = &mut self.progress;
        let (tests, passed_before, failed_before, ignored_before) = self.before;
        p.passed = passed_before + passed;
        p.failed = failed_before + failed;
        p.ignored = ignored_before + ignored;
        p.tests = tests + passed + failed + ignored;
        self.before = (p.tests, p.passed, p.failed, p.ignored);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_told_apart_by_their_shape() {
        let kinds = [
            (
                "   Compiling foundry_space v0.1.0 (F:\\code\\crates\\foundry_space)",
                Kind::Step,
            ),
            (
                "    Finished `release` profile [optimized] target(s) in 6m 34s",
                Kind::Step,
            ),
            (
                "     Running unittests src\\lib.rs (target\\debug\\deps\\a-b2445452.exe)",
                Kind::Step,
            ),
            ("   Doc-tests foundry_sim", Kind::Step),
            (
                "error[E0609]: no field `plants` on type `world::World`",
                Kind::Error,
            ),
            (
                "error: could not compile `foundry_worldgen` (lib test) due to 1 previous error",
                Kind::Error,
            ),
            ("warning: unused variable: `x`", Kind::Warning),
            (
                "warning: build failed, waiting for other jobs to finish...",
                Kind::Warning,
            ),
            (
                "test cliffs::tests::probe_stretches_near_ends ... ok",
                Kind::Passed,
            ),
            (
                "test terrain::golden::the_terrain_meshes_stay_as_they_are ... FAILED",
                Kind::Failed,
            ),
            ("test foo ... ignored, needs a GPU", Kind::Ignored),
            ("test foo - should panic ... ok", Kind::Passed),
            (
                "test bar ... bench:         123.45 ns/iter (+/- 6.78)",
                Kind::Passed,
            ),
            (
                "test result: FAILED. 803 passed; 1 failed; 5 ignored; 0 measured; 0 filtered out",
                Kind::Failed,
            ),
            (
                "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
                Kind::Passed,
            ),
            (
                "---- terrain::golden::the_heights_stay_as_they_are stdout ----",
                Kind::Failed,
            ),
            (
                "thread 'probe::tests::x' panicked at crates\\a\\src\\probe.rs:103:29:",
                Kind::Failed,
            ),
            (
                "        PASS [   1.000s] (  1/100) my-binary-id test_name",
                Kind::Passed,
            ),
            (
                "        FAIL [   1.000s] my-binary-id test_name",
                Kind::Failed,
            ),
            (
                "  TRY 2 FAIL [   1.000s] ( 16/100) my-binary-id test_name",
                Kind::Failed,
            ),
            (
                "     TIMEOUT [  60.000s] ( 13/100) my-binary-id test_name",
                Kind::Failed,
            ),
            (
                "[12/345] Building CXX object src/CMakeFiles/app.dir/main.cpp.o",
                Kind::Step,
            ),
            (
                "[ 12%] Building CXX object src/CMakeFiles/app.dir/main.cpp.o",
                Kind::Step,
            ),
            (
                "FAILED: [code=1] src/CMakeFiles/app.dir/main.cpp.o",
                Kind::Error,
            ),
            (
                "1/5 Test #1: unit_a ...........................   Passed    0.01 sec",
                Kind::Passed,
            ),
            (
                "2/5 Test #2: unit_b ...........................***Failed    0.02 sec",
                Kind::Failed,
            ),
            // Not what they start like.
            ("errors: 0", Kind::Other),
            ("test harness ready", Kind::Other),
            ("Running the game", Kind::Other),
            ("[info] loaded", Kind::Other),
            (
                "perf: 13.3 ms mean (75 fps), p95 17.5 [main 7.2s] x",
                Kind::Other,
            ),
            ("", Kind::Other),
        ];
        for (line, want) in kinds {
            assert_eq!(kind(line), want, "{line}");
        }
        assert!(
            Kind::Failed.is_trouble() && Kind::Error.is_trouble() && !Kind::Warning.is_trouble()
        );
    }

    #[test]
    fn a_build_tool_says_how_far_it_is() {
        assert_eq!(counts("[12/345] Building CXX object a.o"), Some((12, 345)));
        assert_eq!(counts("[ 12%] Building CXX object a.o"), Some((12, 100)));
        assert_eq!(counts("[100%] Built target app"), Some((100, 100)));
        assert_eq!(counts("[info] x"), None);
        assert_eq!(counts("[3/2] x"), None);
        assert_eq!(counts("no"), None);
    }

    fn read(lines: &[&str]) -> Progress {
        let mut reader = Reader::default();
        for (i, line) in lines.iter().enumerate() {
            reader.line(line, i as u32);
        }
        reader.progress
    }

    #[test]
    fn a_cargo_test_run_is_read_as_it_comes() {
        let p = read(&[
            "   Compiling foundry_space v0.1.0 (F:\\code\\crates\\foundry_space)",
            "warning: unused variable: `x`",
            "  --> crates\\a\\src\\lib.rs:3:9",
            "warning: `foundry_space` (lib) generated 1 warning",
            "   Compiling foundry_sim v0.1.0 (F:\\code\\crates\\foundry_sim)",
            "    Finished `test` profile [unoptimized + debuginfo] target(s) in 41.20s",
            "     Running unittests src\\lib.rs (target\\debug\\deps\\foundry_space-b2445452.exe)",
            "",
            "running 4 tests",
            "test cliffs::tests::a ... ok",
            "test cliffs::tests::b ... ignored, needs a GPU",
            "test terrain::golden::the_heights_stay_as_they_are ... FAILED",
        ]);
        assert_eq!(
            (p.crates, p.newest.as_str(), p.warnings, p.errors),
            (2, "foundry_sim", 1, 0)
        );
        assert_eq!((p.tests, p.passed, p.failed, p.ignored), (4, 1, 1, 1));
        assert_eq!((p.ran(), p.expected()), (3, 4));
        assert_eq!(p.marks, ".iF");
        assert_eq!(
            p.failed_names,
            ["terrain::golden::the_heights_stay_as_they_are"]
        );
        assert_eq!((p.compiling_from, p.testing_from), (Some(0), Some(8)));
        assert_eq!(p.trouble().as_deref(), Some("1 of 4 failed"));

        // The binary's last line corrects what ran into each other; the next binary counts on from there.
        let p = read(&[
            "running 5 tests",
            "test a ... ok",
            "test b ... test c ... ok",
            "ok",
            "test d ... FAILED",
            "test result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.60s",
            "error: test failed, to rerun pass `-p x --lib`",
            "   Doc-tests foundry_sim",
            "running 2 tests",
            "test src\\lib.rs - probe (line 12) ... ok",
            "test bench_it ... bench:         123.45 ns/iter (+/- 6.78)",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 1 measured; 0 filtered out; finished in 0.20s",
        ]);
        assert_eq!(
            (p.tests, p.passed, p.failed, p.ignored, p.errors),
            (7, 5, 1, 1, 0)
        );
        assert_eq!(p.trouble().as_deref(), Some("1 of 7 failed"));
    }

    #[test]
    fn a_build_that_fails_counts_its_errors_not_their_summaries() {
        let p = read(&[
            "    Checking foundry_worldgen v0.1.0 (F:\\code\\crates\\foundry_worldgen)",
            "error[E0609]: no field `plants` on type `world::World`",
            "error: expected one of `!` or `::`, found `x`",
            "error: could not compile `foundry_worldgen` (lib test) due to 2 previous errors",
            "warning: build failed, waiting for other jobs to finish...",
            "error: aborting due to 2 previous errors; 1 warning emitted",
        ]);
        assert_eq!((p.crates, p.errors, p.warnings), (1, 2, 0));
        assert_eq!(p.trouble().as_deref(), Some("2 errors"));
        assert_eq!(
            read(&["error: linking with `link.exe` failed: exit code: 1120"]).errors,
            1
        );
        assert_eq!(read(&["nothing of the kind", "ready"]), Progress::default());
        assert_eq!(read(&[]).trouble(), None);
    }

    #[test]
    fn nextest_ninja_cmake_and_ctest_are_read_too() {
        let p = read(&[
            "    Starting 4 tests across 3 binaries (177 tests skipped)",
            "        PASS [   1.000s] (1/4) my-binary-id test_one",
            "  TRY 1 FAIL [   1.000s] (2/4) my-binary-id test_two",
            "  TRY 2 PASS [   1.000s] (2/4) my-binary-id test_two",
            "       FLAKY [   1.000s] (2/4) my-binary-id test_two",
            "        FAIL [   1.000s] (3/4) my-binary-id tests::test_three",
            "     TIMEOUT [  60.000s] my-binary-id test_four",
        ]);
        assert_eq!(
            (p.tests, p.passed, p.failed, p.marks.as_str()),
            (4, 2, 2, "..FF")
        );
        assert_eq!(
            p.failed_names,
            ["my-binary-id tests::test_three", "my-binary-id test_four"]
        );
        let p = read(&[
            "    Starting 10 tests across 2 binaries",
            "        PASS [   1.000s] a b",
            "     Summary [  15.750s] 8/10 tests run: 5 passed (1 slow, 1 flaky), 2 failed, 1 timed out, 3 skipped",
        ]);
        assert_eq!((p.tests, p.passed, p.failed, p.ignored), (11, 5, 3, 3));

        let p = read(&[
            "[1/345] Building CXX object src/CMakeFiles/app.dir/a.cpp.o",
            "[12/345] Building CXX object src/CMakeFiles/app.dir/main.cpp.o",
            "FAILED: [code=1] src/CMakeFiles/app.dir/main.cpp.o",
            "ninja: build stopped: subcommand failed.",
        ]);
        assert_eq!(
            (p.step, p.errors, p.compiling_from),
            (Some((12, 345)), 1, Some(0))
        );
        assert_eq!(
            read(&["[ 12%] Building CXX object a.o"]).step,
            Some((12, 100))
        );

        let p = read(&[
            "    Start 1: unit_a",
            "1/3 Test #1: unit_a ...........................   Passed    0.01 sec",
            "2/3 Test #2: unit_b ...........................***Failed    0.02 sec",
            "3/3 Test #3: unit_c ...........................***Not Run   0.00 sec",
            "67% tests passed, 1 tests failed out of 3",
        ]);
        assert_eq!((p.tests, p.passed, p.failed, p.ignored), (3, 1, 1, 1));
        assert_eq!(p.failed_names, ["unit_b"]);
    }

    #[test]
    fn progress_is_kept_as_json_whole_or_as_its_counts() {
        let p = read(&[
            "   Compiling a v0.1.0",
            "running 3 tests",
            "test x ... ok",
            "test tab\tand \"quotes\" ... FAILED",
            "[2/9] Building b.o",
        ]);
        let whole = p.json(true);
        assert!(!whole.contains('\t') && !whole.contains('\n'), "{whole}");
        assert_eq!(Progress::parse(&whole), p);
        // The counts only: what a line of the history takes.
        let counts = p.json(false);
        assert_eq!(counts, r#"{"c":1,"f":1,"p":1,"t":3}"#);
        let back = Progress::parse(&counts);
        assert_eq!(
            (back.crates, back.tests, back.passed, back.failed),
            (1, 3, 1, 1)
        );
        assert!(back.marks.is_empty() && back.failed_names.is_empty() && back.step.is_none());
        assert_eq!(back.json(false), counts);
        // Nothing said, nothing written; and what is no JSON says nothing.
        assert_eq!(Progress::default().json(true), "");
        assert!(Progress::parse("").is_empty() && Progress::parse("{").is_empty());
        assert!(Progress::parse(r#"{"t":"many","later":1}"#).is_empty());
        // Only so many marks and names are kept.
        let mut reader = Reader::default();
        for i in 0..MARKS + 50 {
            reader.line(&format!("test t{i} ... FAILED"), 0);
        }
        let p = reader.progress;
        assert_eq!(
            (p.failed as usize, p.marks.len(), p.failed_names.len()),
            (MARKS + 50, MARKS, NAMES)
        );
        assert_eq!(many(1, "error"), "1 error");
    }
}
