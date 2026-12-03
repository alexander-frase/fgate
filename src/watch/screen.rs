//! The screen `fgate watch` draws on: a grid of cells, each with its character, ink and background (`Frame`), rows
//! built from pieces of text in their inks (`Line`), panels with a titled border, and the meters and graphs. A frame
//! is built whole and written over the last one.

use std::collections::VecDeque;

use super::Target;

pub(super) type Rgb = (u8, u8, u8);

/// The screen's background, the panels' and every other row's in a list.
pub(super) const BASE: Rgb = (15, 19, 25);
pub(super) const PANEL: Rgb = (19, 25, 33);
pub(super) const STRIPE: Rgb = (24, 31, 41);
/// The selected job's or run's rows.
pub(super) const SELECT: Rgb = (58, 45, 40);
pub(super) const TEXT: Rgb = (218, 226, 235);
pub(super) const MUTED: Rgb = (139, 156, 175);
/// The empty part of a meter or graph.
pub(super) const TRACK: Rgb = (58, 68, 84);
pub(super) const ACCENT: Rgb = (255, 140, 60);
pub(super) const GREEN: Rgb = (90, 220, 130);
pub(super) const AMBER: Rgb = (245, 195, 70);
pub(super) const RED: Rgb = (245, 90, 90);
pub(super) const CYAN: Rgb = (95, 200, 235);
pub(super) const VIOLET: Rgb = (186, 164, 235);
pub(super) const NIGHT: Rgb = (150, 140, 255);
/// Memory and CPU turn amber, then red, at these shares.
pub(super) const MEMORY_LEVELS: (f64, f64) = (0.7, 0.88);
pub(super) const CPU_LEVELS: (f64, f64) = (0.6, 0.85);
pub(super) const JOB_LEVELS: (f64, f64) = (0.75, 0.92);

/// How a piece of text is drawn: its colour, whether bold, and a background of its own (a chip), if any.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Ink {
    pub(super) fg: Rgb,
    pub(super) bold: bool,
    pub(super) bg: Option<Rgb>,
}

pub(super) const fn ink(fg: Rgb) -> Ink {
    Ink {
        fg,
        bold: false,
        bg: None,
    }
}

pub(super) const fn bold(fg: Rgb) -> Ink {
    Ink {
        fg,
        bold: true,
        bg: None,
    }
}

/// Text on a background of its own: `color` tinted for a state, or muted on a plain chip.
pub(super) fn chip(color: Option<Rgb>) -> Ink {
    match color {
        Some(c) => Ink {
            fg: c,
            bold: true,
            bg: Some(blend(c, BASE, 0.16)),
        },
        None => Ink {
            fg: MUTED,
            bold: false,
            bg: Some(STRIPE),
        },
    }
}

/// A key or command, drawn like a keycap.
pub(super) const KEYCAP: Ink = Ink {
    fg: TEXT,
    bold: true,
    bg: Some(STRIPE),
};

/// Pieces of text in their inks, making one row.
pub(super) type Spans = Vec<(Ink, String)>;

/// A panel's rows: each row's text and its background.
pub(super) type Rows = Vec<(Spans, Rgb)>;

/// Green, amber or red for a share, by its two thresholds.
pub(super) fn level(frac: f64, (warn, bad): (f64, f64)) -> Rgb {
    if frac >= bad {
        RED
    } else if frac >= warn {
        AMBER
    } else {
        GREEN
    }
}

/// The last `n` samples as a one-row sparkline.
pub(super) fn sparkline(history: &VecDeque<f64>, n: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    history
        .iter()
        .skip(history.len().saturating_sub(n))
        .map(|v| BARS[((v * 7.0).round() as usize).min(7)])
        .collect()
}

/// The last `n` samples as a graph two rows tall (top row first), newest on the right, each column coloured by its
/// level. Columns without a sample yet, and empty ones, show a flat baseline.
pub(super) fn graph(history: &VecDeque<f64>, n: usize, levels: (f64, f64)) -> [Spans; 2] {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut top = Line::new(n);
    let mut low = Line::new(n);
    let shown: Vec<f64> = history
        .iter()
        .skip(history.len().saturating_sub(n))
        .copied()
        .collect();
    for _ in shown.len()..n {
        top.push(ink(TRACK), " ");
        low.push(ink(TRACK), "▁");
    }
    for v in shown {
        let eighths = (v * 16.0).round() as usize;
        let color = if eighths == 0 {
            TRACK
        } else {
            level(v, levels)
        };
        let lower = match eighths {
            0 => '▁',
            1..=8 => BARS[eighths - 1],
            _ => '█',
        };
        let upper = if eighths > 8 {
            BARS[(eighths - 9).min(7)]
        } else {
            ' '
        };
        top.push(ink(color), &upper.to_string());
        low.push(ink(color), &lower.to_string());
    }
    [top.done(), low.done()]
}

/// The time `n` one-second samples cover: `34s`, `2 min`.
pub(super) fn span(n: usize) -> String {
    if n < 120 {
        format!("{n}s")
    } else {
        format!("{} min", n / 60)
    }
}

/// At most `n` columns, with an ellipsis where it was cut.
pub(super) fn clip(text: &str, n: usize) -> String {
    if width_of(text) <= n {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = cell_width(c);
        if used + w + 1 > n {
            break;
        }
        out.push(c);
        used += w;
    }
    if n > 0 {
        out.push('…');
    }
    out
}

/// How many terminal columns a character takes: two for East Asian wide characters and most emoji, none for
/// combining marks and joiners, one otherwise.
pub(super) fn cell_width(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036F | 0x200B..=0x200F | 0xFE00..=0xFE0F => 0,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ if c.is_control() => 0,
        _ => 1,
    }
}

/// How many terminal columns a text takes.
pub(super) fn width_of(text: &str) -> usize {
    text.chars().map(cell_width).sum()
}

/// One row of a panel: pieces of text in their inks, cut at the row's width. Pieces in the same ink are joined.
pub(super) struct Line {
    pub(super) spans: Spans,
    pub(super) width: usize,
    pub(super) max: usize,
}

impl Line {
    pub(super) fn new(max: usize) -> Line {
        Line {
            spans: Vec::new(),
            width: 0,
            max,
        }
    }

    pub(super) fn push(&mut self, ink: Ink, piece: &str) {
        let room = self.max.saturating_sub(self.width);
        if room == 0 || piece.is_empty() {
            return;
        }
        let mut cut = String::new();
        let mut used = 0;
        for c in piece.chars() {
            let w = cell_width(c);
            if used + w > room {
                break;
            }
            cut.push(c);
            used += w;
        }
        self.width += used;
        match self.spans.last_mut() {
            Some((last, text)) if *last == ink => text.push_str(&cut),
            _ => self.spans.push((ink, cut)),
        }
    }

    /// A piece set against the right edge.
    pub(super) fn right(&mut self, ink: Ink, piece: &str) {
        self.right_many(&[(ink, piece)]);
    }

    pub(super) fn right_many(&mut self, pieces: &[(Ink, &str)]) {
        let len: usize = pieces.iter().map(|(_, p)| width_of(p)).sum();
        // When the row is full, the pieces are cut at the edge instead.
        let gap = self.max.saturating_sub(self.width + len);
        self.push(ink(TEXT), &" ".repeat(gap));
        for (ink, piece) in pieces {
            self.push(*ink, piece);
        }
    }

    /// A meter `cells` wide: a thin line filled to `frac`, each filled cell green, amber or red by where it sits,
    /// so a fuller meter runs into the warning colours. Anything above nothing shows at least one cell.
    pub(super) fn meter(&mut self, frac: f64, cells: usize, levels: (f64, f64)) {
        let frac = frac.clamp(0.0, 1.0);
        let filled = if frac > 0.0 {
            ((frac * cells as f64).round() as usize).clamp(1, cells)
        } else {
            0
        };
        for i in 0..cells {
            let color = if i < filled {
                level((i as f64 + 0.5) / cells as f64, levels)
            } else {
                TRACK
            };
            self.push(ink(color), "━");
        }
    }

    /// A thin line `cells` wide, filled to `frac` in one colour. Anything above nothing shows at least one cell.
    pub(super) fn bar(&mut self, frac: f64, cells: usize, color: Rgb) {
        let frac = frac.clamp(0.0, 1.0);
        let filled = if frac > 0.0 {
            ((frac * cells as f64).round() as usize).clamp(1, cells)
        } else {
            0
        };
        self.push(ink(color), &"━".repeat(filled));
        self.push(ink(TRACK), &"━".repeat(cells - filled));
    }

    pub(super) fn done(self) -> Spans {
        self.spans
    }
}

/// A rectangle of the screen, in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) w: usize,
    pub(super) h: usize,
}

impl Area {
    pub(super) fn new(x: usize, y: usize, w: usize, h: usize) -> Area {
        Area { x, y, w, h }
    }
}

/// The second half of a wide character, which takes the cell after it.
pub(super) const WIDE_HALF: char = '\0';

/// One screen: each cell's character, ink and background.
pub(super) struct Frame {
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) cells: Vec<(char, Ink, Rgb)>,
    /// What a click in an area means; a later area lies over the earlier ones.
    pub(super) hits: Vec<(Area, Target)>,
}

impl Frame {
    pub(super) fn new(w: usize, h: usize) -> Frame {
        Frame {
            w,
            h,
            cells: vec![(' ', ink(TEXT), BASE); w * h],
            hits: Vec::new(),
        }
    }

    /// A click in `a` means `target`.
    pub(super) fn hit(&mut self, a: Area, target: Target) {
        self.hits.push((a, target));
    }

    /// Writes one character, keeping the cell's background unless the ink brings its own. A wide character that
    /// doesn't fit is left out.
    pub(super) fn put(&mut self, x: usize, y: usize, c: char, ink: Ink) {
        let w = cell_width(c);
        if w == 0 || y >= self.h || x + w > self.w {
            return;
        }
        let at = y * self.w + x;
        // A wide character partly written over loses its other half.
        if self.cells[at].0 == WIDE_HALF && x > 0 {
            self.cells[at - 1].0 = ' ';
        }
        if x + w < self.w && self.cells[at + w].0 == WIDE_HALF {
            self.cells[at + w].0 = ' ';
        }
        for i in 0..w {
            let cell = &mut self.cells[at + i];
            cell.0 = if i == 0 { c } else { WIDE_HALF };
            cell.1 = ink;
            if let Some(bg) = ink.bg {
                cell.2 = bg;
            }
        }
    }

    /// Writes a row of spans from `x`, at most `max` columns.
    pub(super) fn spans(&mut self, x: usize, y: usize, max: usize, spans: &[(Ink, String)]) {
        let mut col = x;
        for (ink, text) in spans {
            for c in text.chars() {
                let w = cell_width(c);
                if col + w > x + max {
                    return;
                }
                self.put(col, y, c, *ink);
                col += w;
            }
        }
    }

    /// Paints an area's background, emptying it.
    pub(super) fn fill(&mut self, a: Area, bg: Rgb) {
        for y in a.y..(a.y + a.h).min(self.h) {
            for x in a.x..(a.x + a.w).min(self.w) {
                self.cells[y * self.w + x] = (' ', ink(TEXT), bg);
            }
        }
    }

    /// A panel: a rounded border in a dimmed `accent`, the title set into its top edge on the left and a status on
    /// the right, then the rows inside, each on its own background, as many as fit.
    pub(super) fn panel(
        &mut self,
        a: Area,
        title: &str,
        status: &[(Ink, String)],
        accent: Rgb,
        rows: &[(Spans, Rgb)],
    ) {
        if a.w < 8 || a.h < 2 {
            return;
        }
        self.fill(a, PANEL);
        let border = ink(blend(accent, PANEL, 0.45));
        let rule = "─".repeat(a.w - 2);
        self.spans(a.x, a.y, a.w, &[(border, format!("╭{rule}╮"))]);
        self.spans(a.x, a.y + a.h - 1, a.w, &[(border, format!("╰{rule}╯"))]);
        for y in a.y + 1..a.y + a.h - 1 {
            self.put(a.x, y, '│', border);
            self.put(a.x + a.w - 1, y, '│', border);
        }
        let title = format!(" {title} ");
        let title_w = width_of(&title);
        self.spans(a.x + 2, a.y, a.w - 4, &[(bold(accent), title)]);
        let status_w: usize = status.iter().map(|(_, s)| width_of(s)).sum();
        if status_w > 0 && title_w + status_w + 7 <= a.w {
            let x = a.x + a.w - 3 - status_w - 1;
            self.put(x, a.y, ' ', border);
            self.spans(x + 1, a.y, status_w, status);
            self.put(x + 1 + status_w, a.y, ' ', border);
        }
        for (i, (spans, bg)) in rows.iter().take(a.h - 2).enumerate() {
            let y = a.y + 1 + i;
            self.fill(Area::new(a.x + 1, y, a.w - 2, 1), *bg);
            self.spans(a.x + 2, y, a.w - 4, spans);
        }
    }

    /// The frame as terminal output: each row placed by the cursor, colours set only where they change. The last
    /// column is filled by erasing to the end of the row in the background colour, so no terminal wraps or
    /// scrolls.
    #[cfg(test)]
    pub(super) fn render(&self) -> String {
        (0..self.h).map(|y| self.render_row(y)).collect::<String>() + RESET
    }

    /// One row as terminal output.
    fn render_row(&self, y: usize) -> String {
        let mut out = format!("\x1b[{};1H", y + 1);
        let mut last: Option<(Rgb, bool, Rgb)> = None;
        for x in 0..self.w.saturating_sub(1) {
            let (c, ink, bg) = self.cells[y * self.w + x];
            if c == WIDE_HALF {
                continue;
            }
            if last != Some((ink.fg, ink.bold, bg)) {
                let (r, g, b) = ink.fg;
                let (br, bgr, bb) = bg;
                let weight = if ink.bold { ";1" } else { "" };
                out += &format!("\x1b[0;38;2;{r};{g};{b};48;2;{br};{bgr};{bb}{weight}m");
                last = Some((ink.fg, ink.bold, bg));
            }
            out.push(c);
        }
        let (br, bgr, bb) = self.cells[y * self.w + self.w - 1].2;
        out + &format!("\x1b[0;48;2;{br};{bgr};{bb}m\x1b[K")
    }

    /// The frame as plain text, each row without the spaces at its end (`fgate watch --frame`).
    pub(super) fn text(&self) -> String {
        let mut text = String::new();
        for y in 0..self.h {
            let row: String = self.cells[y * self.w..(y + 1) * self.w]
                .iter()
                .filter(|c| c.0 != WIDE_HALF)
                .map(|c| c.0)
                .collect();
            text += row.trim_end();
            text.push('\n');
        }
        text
    }

    /// The text of one row, as it shows (for tests).
    #[cfg(test)]
    pub(super) fn row(&self, y: usize) -> String {
        self.cells[y * self.w..(y + 1) * self.w]
            .iter()
            .filter(|c| c.0 != WIDE_HALF)
            .map(|c| c.0)
            .collect()
    }
}

/// `a` mixed with `b`: `share` of `a`.
pub(super) fn blend(a: Rgb, b: Rgb, share: f64) -> Rgb {
    let mix = |x: u8, y: u8| (x as f64 * share + y as f64 * (1.0 - share)).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// Back to the terminal's own colours.
const RESET: &str = "\x1b[0m";

/// What the terminal shows now, so that a new frame writes only the rows that changed.
#[derive(Default)]
pub(super) struct Screen {
    rows: Vec<String>,
    w: usize,
}

impl Screen {
    /// What to write so the terminal shows `f`: every row that differs from what it shows, all of them after the
    /// terminal changed its size.
    pub(super) fn update(&mut self, f: &Frame) -> String {
        if self.w != f.w || self.rows.len() != f.h {
            self.forget();
            self.w = f.w;
        }
        self.rows.resize(f.h, String::new());
        let mut out = String::new();
        for (y, shown) in self.rows.iter_mut().enumerate() {
            let row = f.render_row(y);
            if row != *shown {
                out += &row;
                *shown = row;
            }
        }
        if !out.is_empty() {
            out += RESET;
        }
        out
    }

    /// The next frame is written whole (something else may have written on the terminal).
    pub(super) fn forget(&mut self) {
        self.rows.clear();
    }
}

/// A row as it shows: its text without inks (for tests).
#[cfg(test)]
pub(super) fn shown(spans: &Spans) -> String {
    spans.iter().map(|(_, s)| s.as_str()).collect()
}

/// The column a text starts at in a row, in characters (for tests).
#[cfg(test)]
pub(super) fn at(row: &str, what: &str) -> usize {
    row[..row.find(what).unwrap_or_else(|| panic!("{what} in {row}"))]
        .chars()
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meters_fill_from_green_into_the_warning_colours() {
        let mut l = Line::new(10);
        l.meter(0.95, 10, MEMORY_LEVELS);
        let spans = l.done();
        assert_eq!(
            spans
                .iter()
                .map(|(i, s)| (i.fg, s.chars().count()))
                .collect::<Vec<_>>(),
            [(GREEN, 7), (AMBER, 2), (RED, 1)]
        );
        let mut l = Line::new(10);
        l.meter(0.001, 10, MEMORY_LEVELS);
        let spans = l.done();
        assert_eq!((spans[0].0.fg, spans[0].1.chars().count()), (GREEN, 1));
        assert_eq!((spans[1].0.fg, spans[1].1.chars().count()), (TRACK, 9));
    }

    #[test]
    fn graphs_are_two_rows_tall_with_the_newest_on_the_right() {
        let history: VecDeque<f64> = [0.0, 0.5, 1.0].into();
        let [top, low] = graph(&history, 4, MEMORY_LEVELS);
        assert_eq!(shown(&top), "   █");
        assert_eq!(shown(&low), "▁▁██");
        assert_eq!(low.last().unwrap().0.fg, RED);
        assert_eq!(span(34), "34s");
        assert_eq!(span(150), "2 min");
    }

    #[test]
    fn panels_have_a_titled_border_and_their_rows_inside() {
        let mut f = Frame::new(40, 6);
        let rows = vec![
            (vec![(ink(TEXT), "first".to_string())], PANEL),
            (vec![(ink(TEXT), "x".repeat(60))], STRIPE),
        ];
        let status = vec![(ink(MUTED), "2/2 busy".to_string())];
        f.panel(Area::new(1, 1, 30, 4), "build", &status, ACCENT, &rows);
        assert_eq!(f.row(0), " ".repeat(40));
        assert_eq!(
            f.row(1),
            format!(" ╭─ build ───────── 2/2 busy ─╮{}", " ".repeat(9))
        );
        assert_eq!(
            f.row(2),
            format!(" │ first{}│{}", " ".repeat(22), " ".repeat(9))
        );
        assert_eq!(
            f.row(3),
            format!(" │ {} │{}", "x".repeat(26), " ".repeat(9))
        );
        assert_eq!(f.row(4), format!(" ╰{}╯{}", "─".repeat(28), " ".repeat(9)));
        // The second row sits on the stripe background, inside the border only.
        assert_eq!(f.cells[3 * 40 + 2].2, STRIPE);
        assert_eq!(f.cells[3 * 40 + 1].2, PANEL);
        assert_eq!(f.cells[3 * 40].2, BASE);
    }

    #[test]
    fn chips_bring_their_own_background() {
        let mut f = Frame::new(10, 1);
        f.spans(0, 0, 10, &[(ink(TEXT), "a".into()), (KEYCAP, " k ".into())]);
        assert_eq!(f.cells[0].2, BASE);
        assert!(f.cells[1..4].iter().all(|c| c.2 == STRIPE));
        assert_eq!(f.cells[4].2, BASE);
    }

    #[test]
    fn wide_characters_take_two_cells_and_never_split() {
        let mut f = Frame::new(6, 1);
        f.spans(0, 0, 6, &[(ink(TEXT), "a漢b".to_string())]);
        assert_eq!(f.row(0), "a漢b  ");
        // A wide character that doesn't fit is left out.
        let mut f = Frame::new(3, 1);
        f.spans(0, 0, 3, &[(ink(TEXT), "ab漢".to_string())]);
        assert_eq!(f.row(0), "ab ");
        assert_eq!(clip("漢字漢字", 5), "漢字…");
        assert_eq!(width_of("✓ ✗ ◆ › … ━"), 11);
    }

    #[test]
    fn rendering_sets_colours_only_where_they_change_and_never_touches_the_last_column() {
        let mut f = Frame::new(4, 2);
        f.spans(
            0,
            0,
            4,
            &[
                (bold(ACCENT), "ab".to_string()),
                (ink(TEXT), "cd".to_string()),
            ],
        );
        let out = f.render();
        assert_eq!(
            out.matches("\x1b[0;38;2;255;140;60;48;2;15;19;25;1m")
                .count(),
            1
        );
        assert!(
            out.contains("ab\x1b[0;38;2;218;226;235;48;2;15;19;25mc\x1b[0;48;2;15;19;25m\x1b[K")
        );
        assert!(!out.contains('d'));
    }
}
