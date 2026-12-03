//! What a line of a build's or a test run's output says, as far as fgate can tell from its shape: cargo's status
//! lines, the compiler's errors and warnings, each test's result. `fgate watch` colours a log by it and jumps from
//! one error to the next.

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
}
