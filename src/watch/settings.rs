//! The settings view: every setting with its value in the settings file and what it does, to change in place.
//! Changes are marked until `s` writes them into the file, which keeps its comments (`Config::store`). Commands
//! that start from then on use them, and commands waiting in line read them at once, as they read the file when it
//! changes.

use super::input::Key;
use super::screen::*;
use super::{Snapshot, Target, View};
use crate::config::{Config, SETTINGS};

/// The widest setting's name, and the room its value gets.
const NAME: usize = 19;
const VALUE: usize = 22;

/// The settings as the file has them, and what was changed here and is not saved yet.
#[derive(Default)]
pub(super) struct Edits {
    /// Each setting's value in the file and its default, in the order of `SETTINGS`.
    stored: Vec<u32>,
    defaults: Vec<u32>,
    changed: Vec<Option<u32>>,
    /// What is being typed for the selected setting.
    pub(super) typing: Option<String>,
}

impl Edits {
    /// Reads the file's values again; what was changed here stays, unless the file now says the same.
    pub(super) fn read(&mut self, config: &Config) {
        let stored = Config::stored(config.dir.clone());
        let defaults = Config::defaults(config.dir.clone());
        self.stored = SETTINGS.iter().map(|s| stored.get(s.key)).collect();
        self.defaults = SETTINGS.iter().map(|s| defaults.get(s.key)).collect();
        self.changed.resize(SETTINGS.len(), None);
        for (changed, stored) in self.changed.iter_mut().zip(&self.stored) {
            if *changed == Some(*stored) {
                *changed = None;
            }
        }
    }

    fn value(&self, i: usize) -> u32 {
        self.changed[i].unwrap_or(self.stored[i])
    }

    /// Changes setting `i`, within what it can be.
    fn set(&mut self, i: usize, value: u32) {
        let value = value.clamp(SETTINGS[i].least, SETTINGS[i].most);
        self.changed[i] = (value != self.stored[i]).then_some(value);
    }

    /// The changes not saved yet.
    fn changes(&self) -> Vec<(&'static str, u32)> {
        let changed = self.changed.iter().enumerate();
        changed
            .filter_map(|(i, value)| Some((SETTINGS[i].key, (*value)?)))
            .collect()
    }
}

impl View {
    /// The settings view's frame.
    pub(super) fn settings_view(
        &mut self,
        snap: &Snapshot,
        tick: usize,
        cols: usize,
        rows: usize,
        history: &[crate::gate::Done],
    ) -> Frame {
        let mut f = Frame::new(cols, rows);
        self.header(&mut f, snap, tick, history);
        let a = Area::new(2, 3, cols - 4, rows.saturating_sub(6));
        let w = a.w - 4;
        if self.edits.stored.is_empty() {
            self.edits.read(&snap.config);
        }
        let at = match self.selected {
            Some(Target::Setting(i)) => Some(i),
            _ => None,
        };
        let mut l = Line::new(w);
        l.push(
            ink(MUTED),
            &format!("{:<NAME$} {:<VALUE$} WHAT IT IS", "SETTING", "IN THE FILE"),
        );
        let mut body = vec![(l.done(), PANEL)];
        let mut marks = Vec::new();
        // As many as fit under the heading, scrolled so that the selected one shows.
        let fit = a.h.saturating_sub(3).max(1);
        let from = at.map_or(0, |at| (at + 1).saturating_sub(fit));
        let night = snap.config.night;
        for (i, setting) in SETTINGS.iter().enumerate().skip(from).take(fit) {
            let bg = if at == Some(i) {
                SELECT
            } else if (i - from) % 2 == 1 {
                STRIPE
            } else {
                PANEL
            };
            let mut l = Line::new(w);
            l.push(bold(CYAN), &format!("{:<NAME$} ", setting.key));
            let from_value = l.width;
            match (&self.edits.typing, self.edits.changed[i]) {
                (Some(typed), _) if at == Some(i) => {
                    l.push(bold(TEXT), &format!("{typed}▏"));
                    l.push(
                        ink(MUTED),
                        &format!(" {} to {}", setting.least, setting.most),
                    );
                }
                (_, Some(value)) => {
                    l.push(bold(AMBER), &setting.show(value));
                    l.push(
                        ink(MUTED),
                        &format!("  was {}", setting.show(self.edits.stored[i])),
                    );
                }
                _ => l.push(ink(TEXT), &setting.show(self.edits.stored[i])),
            }
            l.push(
                ink(TEXT),
                &" ".repeat((from_value + VALUE + 1).saturating_sub(l.width)),
            );
            // Of a limit the night has its own of, the one that counts now is marked.
            let nightly = setting.key.starts_with("night_");
            let paired = matches!(
                setting.key.trim_start_matches("night_"),
                "build_slots" | "mem_gb" | "min_free_gb"
            );
            if paired && nightly == night {
                l.push(ink(if night { NIGHT } else { AMBER }), "● ");
            } else {
                l.push(ink(TEXT), "  ");
            }
            l.push(ink(MUTED), setting.what);
            body.push((l.done(), bg));
            marks.push((1 + i - from, 1, Target::Setting(i)));
        }
        if body.len() + 3 <= a.h.saturating_sub(2) {
            body.push((Spans::new(), PANEL));
            let mut l = Line::new(w);
            l.push(ink(if night { NIGHT } else { AMBER }), "● ");
            l.push(
                ink(MUTED),
                if night {
                    "counts now, at night. "
                } else {
                    "counts now, by day. "
                },
            );
            l.push(
                ink(MUTED),
                "Commands that start after a change is saved use it; commands waiting in line read it at once.",
            );
            body.push((l.done(), PANEL));
        }
        let pending = self.edits.changes().len();
        let status = if pending > 0 {
            vec![(
                bold(AMBER),
                format!("{pending} changed, not saved yet: s saves, Esc drops"),
            )]
        } else {
            vec![(ink(MUTED), snap.config.file().display().to_string())]
        };
        f.panel(a, "settings", &status, ACCENT, &body);
        self.mark(&mut f, a, &marks);

        let typed = match (&self.edits.typing, at) {
            (Some(typed), Some(i)) => Some(format!("{} = {typed}▏", SETTINGS[i].key)),
            _ => None,
        };
        let mut keys: Vec<(&str, Key, &str)> = if typed.is_some() {
            vec![("Enter", Key::Enter, "set"), ("Esc", Key::Esc, "leave it")]
        } else {
            vec![
                ("↑↓", Key::Down, "select"),
                ("←→", Key::Right, "change"),
                ("Enter", Key::Enter, "type a value"),
                ("d", Key::Char('d'), "default"),
            ]
        };
        if typed.is_none() {
            if pending > 0 {
                keys.push(("s", Key::Char('s'), "save"));
            }
            keys.extend([
                ("?", Key::Char('?'), "keys"),
                ("q", Key::Char('q'), "close"),
            ]);
        }
        self.footer(&mut f, &snap.config, &keys, typed);
        f
    }

    /// A key in the settings view that is its own. Says whether it was.
    pub(super) fn settings_key(&mut self, key: Key, snap: &Snapshot) -> bool {
        let at = match self.selected {
            Some(Target::Setting(i)) => Some(i),
            _ => None,
        };
        if let Some(typed) = &mut self.edits.typing {
            match (key, at) {
                (Key::Char(c), _) if c.is_ascii_digit() && typed.len() < 6 => typed.push(c),
                (Key::Backspace, _) => {
                    typed.pop();
                }
                (Key::Enter, Some(i)) => {
                    if let Ok(value) = typed.parse() {
                        self.edits.set(i, value);
                    }
                    self.edits.typing = None;
                }
                (Key::Esc, _) | (Key::Enter, None) => self.edits.typing = None,
                _ => {}
            }
            return true;
        }
        match (key, at) {
            (Key::Left | Key::Char('-'), Some(i)) => {
                self.edits.set(i, self.edits.value(i).saturating_sub(1));
            }
            (Key::Right | Key::Char('+' | '='), Some(i)) => {
                self.edits.set(i, self.edits.value(i) + 1);
            }
            (Key::Char('d'), Some(i)) => self.edits.set(i, self.edits.defaults[i]),
            (Key::Left | Key::Right | Key::Char('-' | '+' | '=' | 'd'), None) => {
                self.say("select a setting first, with ↑↓ or a click");
            }
            (Key::Char('s'), _) => self.save_settings(snap),
            // First the changes go, then the selection.
            (Key::Esc, _) if !self.edits.changes().is_empty() => {
                let n = self.edits.changes().len();
                self.edits.changed.fill(None);
                self.say(&format!(
                    "dropped {n} change{}: the file is as it was",
                    if n == 1 { "" } else { "s" }
                ));
            }
            _ => return false,
        }
        true
    }

    /// Writes what was changed into the settings file.
    fn save_settings(&mut self, snap: &Snapshot) {
        let changes = self.edits.changes();
        if changes.is_empty() {
            return self
                .say("nothing is changed: ←→ change the selected setting, Enter types a value");
        }
        match snap.config.store(&changes) {
            Ok(()) => {
                let names: Vec<&str> = changes.iter().map(|(key, _)| *key).collect();
                self.say(&format!(
                    "saved {}: commands that start from now on use it, those in line read it at once",
                    names.join(", ")
                ));
                self.edits.changed.fill(None);
                self.edits.read(&snap.config);
            }
            Err(e) => self.say(&format!(
                "could not write {}: {e}",
                snap.config.file().display()
            )),
        }
    }
}
