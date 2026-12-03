//! What `fgate watch` is told from the keyboard and the mouse, as one kind of event on every system. Windows hands
//! them over as console records (`sys::windows`); a Unix terminal sends bytes and escape sequences, which the
//! `Parser` here reads.

/// A key, as far as `fgate watch` tells keys apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
    Backspace,
    Tab,
    BackTab,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    Char(char),
}

/// Something the person at the terminal did. Positions are cells from the top left, counted from 0.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Key(Key),
    /// The left button went down.
    Click {
        x: usize,
        y: usize,
    },
    Wheel {
        x: usize,
        y: usize,
        up: bool,
    },
    /// The terminal changed its size: draw again. Only the Windows console says so; elsewhere the next frame,
    /// a quarter of a second later at most, finds the new size.
    #[cfg_attr(unix, allow(dead_code))]
    Resize,
}

impl Key {
    /// A key by its name, as `fgate watch --frame` takes them: `down`, `enter`, `pgup`, or the character itself.
    pub fn named(name: &str) -> Option<Key> {
        Some(match name {
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "enter" => Key::Enter,
            "esc" => Key::Esc,
            "backspace" => Key::Backspace,
            "tab" => Key::Tab,
            "backtab" => Key::BackTab,
            "pgup" => Key::PageUp,
            "pgdn" => Key::PageDown,
            "home" => Key::Home,
            "end" => Key::End,
            "delete" => Key::Delete,
            "space" => Key::Char(' '),
            _ => {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Key::Char(c),
                    _ => return None,
                }
            }
        })
    }
}

/// Reads what a terminal sends: characters, and the escape sequences of the other keys and of the mouse (SGR
/// reports, `\x1b[<b;x;yM`). Bytes may come in any pieces; what is not complete yet is kept for the next.
#[cfg(any(unix, test))]
#[derive(Default)]
pub struct Parser {
    pending: Vec<u8>,
}

#[cfg(any(unix, test))]
impl Parser {
    /// Takes more bytes and gives the events that are complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut at = 0;
        while at < self.pending.len() {
            match read(&self.pending[at..]) {
                Read::Event(event, used) => {
                    events.push(event);
                    at += used;
                }
                Read::Skip(used) => at += used,
                Read::More => break,
            }
        }
        self.pending.drain(..at);
        events
    }

    /// Whether an escape character waits for the rest of its sequence, which may never come: the Esc key sends
    /// the same character alone.
    pub fn waits(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Nothing more came: what waits is the Esc key (and whatever was typed after it).
    pub fn give_up(&mut self) -> Vec<Event> {
        let rest = std::mem::take(&mut self.pending);
        let mut events = Vec::new();
        if rest.first() == Some(&0x1b) {
            events.push(Event::Key(Key::Esc));
            events.extend(self.feed(&rest[1..]));
            // A second sequence cut short is not waited for again.
            self.pending.clear();
        }
        events
    }
}

#[cfg(any(unix, test))]
enum Read {
    Event(Event, usize),
    /// Bytes that mean nothing here.
    Skip(usize),
    /// The sequence isn't complete yet.
    More,
}

#[cfg(any(unix, test))]
fn read(bytes: &[u8]) -> Read {
    let key = |k: Key, used: usize| Read::Event(Event::Key(k), used);
    match bytes[0] {
        0x1b => match bytes.get(1) {
            None => Read::More,
            // CSI: parameters, then a final byte.
            Some(b'[') => {
                // The mouse as terminals reported it before SGR: three bytes follow.
                if bytes.get(2) == Some(&b'M') {
                    return if bytes.len() >= 6 {
                        Read::Skip(6)
                    } else {
                        Read::More
                    };
                }
                let Some(end) = bytes[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return Read::More;
                };
                let used = end + 3;
                let params = std::str::from_utf8(&bytes[2..2 + end]).unwrap_or("");
                match csi(params, bytes[2 + end]) {
                    Some(event) => Read::Event(event, used),
                    None => Read::Skip(used),
                }
            }
            // SS3: the arrows and Home/End in application mode.
            Some(b'O') => match bytes.get(2) {
                None => Read::More,
                Some(b'A') => key(Key::Up, 3),
                Some(b'B') => key(Key::Down, 3),
                Some(b'C') => key(Key::Right, 3),
                Some(b'D') => key(Key::Left, 3),
                Some(b'H') => key(Key::Home, 3),
                Some(b'F') => key(Key::End, 3),
                Some(_) => Read::Skip(3),
            },
            // Esc, then another key (or Alt with it): the Esc counts, the rest is read next.
            Some(_) => key(Key::Esc, 1),
        },
        b'\r' | b'\n' => key(Key::Enter, 1),
        b'\t' => key(Key::Tab, 1),
        0x7f | 0x08 => key(Key::Backspace, 1),
        b if b < 0x20 => Read::Skip(1),
        b => {
            // One character, which may take several bytes.
            let len = match b {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => return Read::Skip(1),
            };
            if bytes.len() < len {
                return Read::More;
            }
            match std::str::from_utf8(&bytes[..len])
                .ok()
                .and_then(|s| s.chars().next())
            {
                Some(c) => key(Key::Char(c), len),
                None => Read::Skip(1),
            }
        }
    }
}

/// A control sequence's event, from its parameters and final byte.
#[cfg(any(unix, test))]
fn csi(params: &str, last: u8) -> Option<Event> {
    if let Some(mouse) = params.strip_prefix('<') {
        let mut n = mouse.split(';').map(|p| p.parse::<usize>().ok());
        let (button, x, y) = (n.next()??, n.next()??, n.next()??);
        let (x, y) = (x.saturating_sub(1), y.saturating_sub(1));
        // Shift, Alt and Ctrl held (4, 8, 16) change nothing here; 32 is the mouse moving.
        let button = button & !(4 | 8 | 16);
        return match (button, last) {
            (0, b'M') => Some(Event::Click { x, y }),
            (64, b'M') => Some(Event::Wheel { x, y, up: true }),
            (65, b'M') => Some(Event::Wheel { x, y, up: false }),
            _ => None,
        };
    }
    // `1;5A` is an arrow with Ctrl held: the key is the same.
    let first = params.split(';').next().unwrap_or("");
    Some(Event::Key(match (last, first) {
        (b'A', _) => Key::Up,
        (b'B', _) => Key::Down,
        (b'C', _) => Key::Right,
        (b'D', _) => Key::Left,
        (b'H', _) => Key::Home,
        (b'F', _) => Key::End,
        (b'Z', _) => Key::BackTab,
        (b'~', "1" | "7") => Key::Home,
        (b'~', "4" | "8") => Key::End,
        (b'~', "3") => Key::Delete,
        (b'~', "5") => Key::PageUp,
        (b'~', "6") => Key::PageDown,
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(bytes: &[u8]) -> Vec<Event> {
        Parser::default().feed(bytes)
    }

    #[test]
    fn keys_come_as_characters_and_escape_sequences() {
        let k = |k| Event::Key(k);
        assert_eq!(
            keys(b"j\r\x1b[A\x1b[B\x1bOC\x1b[5~\x1b[6~\x1b[H\x1b[4~\x1b[Z\x7f\t"),
            [
                k(Key::Char('j')),
                k(Key::Enter),
                k(Key::Up),
                k(Key::Down),
                k(Key::Right),
                k(Key::PageUp),
                k(Key::PageDown),
                k(Key::Home),
                k(Key::End),
                k(Key::BackTab),
                k(Key::Backspace),
                k(Key::Tab),
            ]
        );
        // With Ctrl held, and a character of several bytes.
        assert_eq!(keys(b"\x1b[1;5A"), [k(Key::Up)]);
        assert_eq!(
            keys("ä/".as_bytes()),
            [k(Key::Char('ä')), k(Key::Char('/'))]
        );
        // Sequences that mean nothing here are passed over, also the old mouse reports.
        assert_eq!(
            keys(b"\x1b[200~x\x1b[M !!y\x01"),
            [k(Key::Char('x')), k(Key::Char('y'))]
        );
    }

    #[test]
    fn the_mouse_reports_clicks_and_the_wheel_from_zero() {
        assert_eq!(keys(b"\x1b[<0;12;5M"), [Event::Click { x: 11, y: 4 }]);
        // The button going up, and the mouse moving, are nothing.
        assert!(keys(b"\x1b[<0;12;5m\x1b[<35;1;1M\x1b[<2;1;1M").is_empty());
        assert_eq!(
            keys(b"\x1b[<64;3;9M\x1b[<65;3;9M\x1b[<68;3;9M"),
            [
                Event::Wheel {
                    x: 2,
                    y: 8,
                    up: true
                },
                Event::Wheel {
                    x: 2,
                    y: 8,
                    up: false
                },
                Event::Wheel {
                    x: 2,
                    y: 8,
                    up: true
                },
            ]
        );
    }

    #[test]
    fn a_sequence_in_pieces_waits_for_its_end_and_a_lone_escape_is_the_key() {
        let mut p = Parser::default();
        assert!(p.feed(b"\x1b").is_empty());
        assert!(p.waits());
        assert!(p.feed(b"[<0;1").is_empty());
        assert_eq!(
            p.feed(b";1Mq"),
            [Event::Click { x: 0, y: 0 }, Event::Key(Key::Char('q'))]
        );
        assert!(!p.waits());
        // Nothing follows the escape character: it was the key.
        assert!(p.feed(b"\x1b").is_empty());
        assert_eq!(p.give_up(), [Event::Key(Key::Esc)]);
        assert!(!p.waits());
        // Esc, then a key at once.
        assert_eq!(
            p.feed(b"\x1bq"),
            [Event::Key(Key::Esc), Event::Key(Key::Char('q'))]
        );
        // Half a character waits too.
        assert!(p.feed(&"ä".as_bytes()[..1]).is_empty());
        assert_eq!(p.feed(&"ä".as_bytes()[1..]), [Event::Key(Key::Char('ä'))]);
    }

    #[test]
    fn keys_have_names() {
        assert_eq!(Key::named("down"), Some(Key::Down));
        assert_eq!(Key::named("?"), Some(Key::Char('?')));
        assert_eq!(Key::named("nothing"), None);
    }
}
