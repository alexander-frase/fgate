//! The last 24 hours of the history, summed up for `fgate watch`'s stats panel: how many runs and how many failed,
//! how busy the slots were, each class's run times and waits, and the longest, heaviest and busiest.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use super::screen::*;
use crate::gate::{self, CLASSES, Done};

/// From this width the stats' class table has a median column.
const MEDIAN_FROM: usize = 38;

/// One class's figures in the stats.
#[derive(Debug, PartialEq)]
pub(super) struct ClassStats {
    pub(super) name: String,
    pub(super) runs: usize,
    pub(super) failed: usize,
    pub(super) avg: Duration,
    pub(super) median: Duration,
    /// The average wait, runs that didn't wait counting as none.
    pub(super) wait: Duration,
}

/// The runs in the history since some time, summed up.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Stats {
    pub(super) runs: usize,
    pub(super) failed: usize,
    /// Each class that ran, in the order of `CLASSES`, any other name after them.
    pub(super) classes: Vec<ClassStats>,
    /// How many runs waited at all, and the longest wait.
    pub(super) waited: usize,
    pub(super) longest_wait: Duration,
    /// The longest run: its time, class and checkout.
    pub(super) longest: Option<(Duration, String, String)>,
    /// The most memory one run took, and its checkout.
    pub(super) heaviest: Option<(u64, String)>,
    /// The checkout whose runs took longest altogether, and how long.
    pub(super) busiest: Option<(String, Duration)>,
}

impl Stats {
    /// The runs that ended after `since` (Unix seconds).
    pub(super) fn of(history: &[Done], since: u64) -> Stats {
        let runs: Vec<&Done> = history.iter().filter(|d| d.ended > since).collect();
        let mut names: Vec<&str> = CLASSES.iter().map(|c| c.name()).collect();
        for d in &runs {
            if !names.contains(&d.class.as_str()) {
                names.push(&d.class);
            }
        }
        let classes = names
            .into_iter()
            .filter_map(|name| {
                let mine: Vec<&&Done> = runs.iter().filter(|d| d.class == name).collect();
                let n = mine.len();
                let mut ran: Vec<Duration> = mine.iter().map(|d| d.ran).collect();
                ran.sort();
                let median = match n {
                    0 => return None,
                    _ if n % 2 == 1 => ran[n / 2],
                    _ => (ran[n / 2 - 1] + ran[n / 2]) / 2,
                };
                Some(ClassStats {
                    name: name.to_string(),
                    runs: n,
                    failed: mine.iter().filter(|d| d.code != 0).count(),
                    avg: ran.iter().sum::<Duration>() / n as u32,
                    median,
                    wait: mine.iter().map(|d| d.waited).sum::<Duration>() / n as u32,
                })
            })
            .collect();
        let mut by_place: HashMap<&str, Duration> = HashMap::new();
        for d in &runs {
            *by_place.entry(&d.place).or_default() += d.ran;
        }
        Stats {
            runs: runs.len(),
            failed: runs.iter().filter(|d| d.code != 0).count(),
            classes,
            waited: runs.iter().filter(|d| d.waited.as_secs() >= 1).count(),
            longest_wait: runs.iter().map(|d| d.waited).max().unwrap_or_default(),
            longest: runs
                .iter()
                .max_by_key(|d| d.ran)
                .map(|d| (d.ran, d.class.clone(), d.place.clone())),
            heaviest: runs
                .iter()
                .filter(|d| d.peak > 0)
                .max_by_key(|d| d.peak)
                .map(|d| (d.peak, d.place.clone())),
            busiest: by_place
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
                .map(|(place, time)| (place.to_string(), time)),
        }
    }
}

/// How busy the build and GPU slots were over the last `within` seconds, in `n` columns, oldest first: each
/// column's job time over what `slots` slots hold in it. `spans` are the jobs' (start, end) in Unix seconds; a
/// column above 1 had `now` or `solo` runs beside full slots.
pub(super) fn busy(
    spans: impl Iterator<Item = (u64, u64)>,
    now: u64,
    within: u64,
    n: usize,
    slots: usize,
) -> VecDeque<f64> {
    let mut load = vec![0.0; n];
    let start = now.saturating_sub(within);
    let step = within as f64 / n.max(1) as f64;
    for (from, to) in spans {
        let (from, to) = (from.max(start), to.min(now));
        if to <= from {
            continue;
        }
        // Where the job starts and ends, in columns.
        let a = (from - start) as f64 / step;
        let b = (to - start) as f64 / step;
        for (i, cell) in load
            .iter_mut()
            .enumerate()
            .take((b.ceil() as usize).min(n))
            .skip(a.floor() as usize)
        {
            *cell += ((i + 1) as f64).min(b) - (i as f64).max(a);
        }
    }
    load.into_iter().map(|v| v / slots.max(1) as f64).collect()
}

/// A share of runs as a percentage: `0%`, `<1%`, `41%`.
pub(super) fn percent(part: usize, of: usize) -> String {
    let p = (part * 100) as f64 / of.max(1) as f64;
    if part > 0 && p < 0.5 {
        "<1%".to_string()
    } else {
        format!("{p:.0}%")
    }
}

/// The stats panel's rows, most telling first so a short panel cuts the rest: the runs and failures, how busy
/// the slots were (`load`, from `busy`), each class's runs, run time, wait and failures, then the longest run and
/// wait, the most memory and the busiest checkout.
pub(super) fn stats_rows(
    stats: &Stats,
    load: &VecDeque<f64>,
    slots: usize,
    width: usize,
) -> Vec<Spans> {
    let mut rows = Vec::new();
    let mut l = Line::new(width);
    if stats.runs == 0 {
        l.push(ink(MUTED), "no runs yet");
    } else {
        l.push(bold(TEXT), &format!("{} runs", stats.runs));
        l.push(ink(MUTED), "   ");
        if stats.failed > 0 {
            l.push(
                ink(RED),
                &format!(
                    "{} failed ({})",
                    stats.failed,
                    percent(stats.failed, stats.runs)
                ),
            );
        } else {
            l.push(ink(GREEN), "none failed");
        }
    }
    rows.push(l.done());
    rows.push(Spans::new());

    let at_once = load.iter().sum::<f64>() / load.len().max(1) as f64 * slots as f64;
    let mut l = Line::new(width);
    l.push(ink(MUTED), "slots in use");
    l.right(ink(TEXT), &format!("{at_once:.1} of {slots} on average"));
    rows.push(l.done());
    rows.extend(graph(load, width, JOB_LEVELS));
    let mut l = Line::new(width);
    l.push(ink(MUTED), "24 h ago");
    l.right(ink(MUTED), "now");
    rows.push(l.done());
    if stats.runs == 0 {
        return rows;
    }
    rows.push(Spans::new());

    // A table of the classes.
    let median = width >= MEDIAN_FROM;
    let mut heading = format!("{:<6}{:>5}{:>7}", "class", "runs", "avg");
    if median {
        heading += &format!("{:>7}", "median");
    }
    heading += &format!("{:>7}{:>6}", "wait", "fail");
    let mut l = Line::new(width);
    l.push(ink(MUTED), &heading);
    rows.push(l.done());
    for c in &stats.classes {
        let mut l = Line::new(width);
        l.push(ink(CYAN), &format!("{:<6}", clip(&c.name, 5)));
        l.push(ink(TEXT), &format!("{:>5}", c.runs));
        l.push(bold(TEXT), &format!("{:>7}", gate::duration(c.avg)));
        if median {
            l.push(ink(TEXT), &format!("{:>7}", gate::duration(c.median)));
        }
        let wait = if c.wait.as_secs() >= 60 { AMBER } else { MUTED };
        l.push(ink(wait), &format!("{:>7}", gate::duration(c.wait)));
        let fail = if c.failed > 0 { RED } else { MUTED };
        l.push(ink(fail), &format!("{:>6}", percent(c.failed, c.runs)));
        rows.push(l.done());
    }
    rows.push(Spans::new());

    // The extremes.
    let room = width.saturating_sub(12);
    let mut facts: Vec<(&str, String)> = Vec::new();
    if stats.waited > 0 {
        facts.push((
            "waited",
            format!(
                "{} runs, up to {}",
                stats.waited,
                gate::duration(stats.longest_wait)
            ),
        ));
    } else {
        facts.push(("waited", "no run waited".to_string()));
    }
    if let Some((ran, class, place)) = &stats.longest {
        facts.push((
            "longest",
            format!("{} {class} {place}", gate::duration(*ran)),
        ));
    }
    if let Some((peak, place)) = &stats.heaviest {
        facts.push(("most memory", format!("{} {place}", gate::size(*peak))));
    }
    if let Some((place, time)) = &stats.busiest {
        facts.push(("busiest", format!("{} {place}", gate::duration(*time))));
    }
    for (key, value) in facts {
        let mut l = Line::new(width);
        l.push(ink(MUTED), &format!("{key:<12}"));
        l.push(ink(TEXT), &clip(&value, room));
        rows.push(l.done());
    }
    rows
}

/// The stats on one row, for narrower terminals: the runs and failures, the waits, each class's average run time.
pub(super) fn stats_row(stats: &Stats, width: usize) -> Spans {
    let mut l = Line::new(width);
    l.push(ink(MUTED), "last 24 h  ");
    if stats.runs == 0 {
        l.push(ink(MUTED), "no runs yet");
        return l.done();
    }
    l.push(ink(TEXT), &format!("{} runs", stats.runs));
    if stats.failed > 0 {
        l.push(ink(MUTED), " · ");
        l.push(
            ink(RED),
            &format!("{} failed", percent(stats.failed, stats.runs)),
        );
    }
    if stats.waited > 0 {
        l.push(
            ink(MUTED),
            &format!(
                " · {} waited, up to {}",
                stats.waited,
                gate::duration(stats.longest_wait)
            ),
        );
    }
    for c in &stats.classes {
        l.push(ink(MUTED), &format!(" · {} avg ", c.name));
        l.push(ink(TEXT), &gate::duration(c.avg));
    }
    l.done()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        ended: u64,
        class: &str,
        place: &str,
        ran: u64,
        waited: u64,
        peak: u64,
        code: i32,
    ) -> Done {
        Done {
            ended,
            class: class.into(),
            place: place.into(),
            command: "cargo build".into(),
            ran: Duration::from_secs(ran),
            waited: Duration::from_secs(waited),
            peak,
            code,
            summary: Default::default(),
        }
    }

    fn sample() -> Vec<Done> {
        vec![
            run(5_000, "gpu", "hub", 30, 0, 6 << 30, 0),
            run(4_900, "build", "hub", 600, 90, 9 << 30, 101),
            run(4_800, "build", "fgate", 20, 0, 300 << 20, 0),
            run(4_700, "build", "fgate", 40, 30, 400 << 20, 0),
            run(4_600, "now", "fgate", 2, 0, 0, 0),
            // Before the window.
            run(100, "build", "old", 9_000, 900, 30 << 30, 1),
        ]
    }

    #[test]
    fn stats_sum_up_the_runs_in_the_window() {
        let s = Stats::of(&sample(), 1_000);
        assert_eq!((s.runs, s.failed, s.waited), (5, 1, 2));
        assert_eq!(s.longest_wait, Duration::from_secs(90));
        assert_eq!(
            s.longest,
            Some((Duration::from_secs(600), "build".into(), "hub".into()))
        );
        assert_eq!(s.heaviest, Some((9 << 30, "hub".into())));
        assert_eq!(s.busiest, Some(("hub".into(), Duration::from_secs(630))));
        let names: Vec<&str> = s.classes.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["build", "gpu", "now"]);
        let build = &s.classes[0];
        assert_eq!((build.runs, build.failed), (3, 1));
        assert_eq!(build.avg, Duration::from_secs(220));
        assert_eq!(build.median, Duration::from_secs(40));
        assert_eq!(build.wait, Duration::from_secs(40));
        // An even count's median is the middle two's average.
        let two = [
            run(10, "solo", "x", 10, 0, 0, 0),
            run(9, "solo", "x", 30, 0, 0, 0),
        ];
        assert_eq!(
            Stats::of(&two, 0).classes[0].median,
            Duration::from_secs(20)
        );
        assert_eq!(Stats::of(&[], 0), Stats::default());
    }

    #[test]
    fn busy_spreads_each_job_over_the_columns_it_ran_in() {
        // Four columns of 100 s; two slots.
        let load = busy(
            [(50, 150), (100, 400), (350, 500)].into_iter(),
            400,
            400,
            4,
            2,
        );
        assert_eq!(Vec::from(load), [0.25, 0.75, 0.5, 0.75]);
        // Jobs outside the window count only for their part in it.
        let load = busy([(0, 1_000)].into_iter(), 1_000, 400, 2, 1);
        assert_eq!(Vec::from(load), [1.0, 1.0]);
    }

    #[test]
    fn stats_rows_fit_and_cut_the_median_when_narrow() {
        let s = Stats::of(&sample(), 1_000);
        let load: VecDeque<f64> = vec![0.5; 50].into();
        for width in [34, 38, 50] {
            let rows: Vec<String> = stats_rows(&s, &load, 7, width).iter().map(shown).collect();
            for row in &rows {
                assert!(width_of(row) <= width, "{width}: {row}");
            }
            assert_eq!(rows[0], "5 runs   1 failed (20%)");
            assert!(rows[2].ends_with("3.5 of 7 on average"), "{}", rows[2]);
            let heading = rows.iter().find(|r| r.starts_with("class")).unwrap();
            assert_eq!(
                heading.contains("median"),
                width >= MEDIAN_FROM,
                "{heading}"
            );
            let build = rows.iter().find(|r| r.starts_with("build")).unwrap();
            assert_eq!(at(build, "33%"), at(heading, "fail") + 1, "{build}");
            assert!(rows.iter().any(|r| r == "waited      2 runs, up to 1m30s"));
            assert!(rows.iter().any(|r| r == "most memory 9.0 GB hub"));
            assert!(rows.iter().any(|r| r == "busiest     10m30s hub"));
        }
        let none = stats_rows(&Stats::default(), &load, 7, 34);
        assert_eq!(shown(&none[0]), "no runs yet");
        assert_eq!(none.len(), 6);
        let row = shown(&stats_row(&s, 200));
        assert_eq!(
            row,
            "last 24 h  5 runs · 20% failed · 2 waited, up to 1m30s · build avg 3m40s · gpu avg 30s · now avg 2s"
        );
    }
}
