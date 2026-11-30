//! The soft keyboard, through a text field.
//!
//! A phone keyboard types into a focused text field, not into a canvas (on
//! Android Exact hands keys only to a focused field), and it sends text,
//! corrections and input-method compositions rather than key presses. So the
//! terminal screen keeps a small field focused (mobile/DESIGN.md's input
//! field above the accessory bar) whose value is never the input line
//! itself: between edits the view writes a sentinel back into it (one
//! invisible, deletable character), so Backspace on it always has something
//! to delete and is always heard. While an input method composes
//! (`isComposing`), nothing is sent: the composing text is shown at the cursor
//! ([`Field::preedit`]) and sent whole when it is committed.
//!
//! **The view's reset is not always applied.** Exact replaces a field's text
//! with the app's value only when that value answers the field's newest edit:
//! when the next key arrives before the reset lands (a fast typist, an input
//! method committing a word, `adb shell input text`), the reset is dropped and
//! the field keeps what was typed. Diffing every value against a fixed
//! sentinel then sends that text again with every key (`echo` typed as
//! `eecheccheo`), and a Backspace on a field the reset emptied is never heard.
//! So the field is diffed against **what it holds**, and the view's resets
//! alternate between two sentinels ([`SENTINEL`] and [`SENTINEL_B`]) so that a
//! value tells which state it grew from: the one the last reset asked for (the
//! reset landed), or the one before (it did not). The view writes
//! [`Field::reset`] after every answer, never a constant.

/// What the field holds between edits: one zero-width space, invisible,
/// deletable, and never part of what is typed. The view starts with it.
pub const SENTINEL: &str = "\u{200B}";
/// The other sentinel (a word joiner, zero-width and a grapheme of its own as
/// U+200B is): resets alternate between the two.
pub const SENTINEL_B: &str = "\u{2060}";

const A: char = '\u{200B}';
const B: char = '\u{2060}';

fn is_sentinel(c: char) -> bool {
    c == A || c == B
}

/// What one edit of the field means for the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Backspace, this many times.
    Backspace(usize),
    /// Text typed (a commit of a composition included).
    Text(String),
    /// Enter (a newline in the field).
    Enter,
}

/// The field's tracker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    preedit: String,
    /// The sentinel the view was last asked to write.
    target: char,
    /// A value grown from `target` came back: the reset landed.
    landed: bool,
    /// What the field holds as far as this side knows: the last value whose
    /// edits were sent (or the reset it was asked for, once that landed).
    last: String,
    /// The field's value while it composes (what a commit with no edit of
    /// its own leaves in it: [`Field::commit_held`]).
    composed: String,
}

impl Default for Field {
    fn default() -> Self {
        Field { preedit: String::new(), target: A, landed: true, last: SENTINEL.into(), composed: String::new() }
    }
}

impl Field {
    /// Nothing composing; the view holds [`SENTINEL`].
    pub fn new() -> Field {
        Field::default()
    }

    /// The text an input method is composing, to draw at the cursor.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    /// Whether an input method is composing.
    pub fn composing(&self) -> bool {
        !self.preedit.is_empty()
    }

    /// What the view writes into the field now (after every answer), or
    /// `None` while an input method composes (the composition is the field's).
    pub fn reset(&self) -> Option<String> {
        (!self.composing()).then(|| self.target.to_string())
    }

    /// The field's value changed to `value`; `composing` is the input event's
    /// `isComposing`. Returns the edits to send, in order. The view then
    /// writes [`Field::reset`] back into the field.
    pub fn input(&mut self, value: &str, composing: bool) -> Vec<Edit> {
        let other = if self.target == A { B } else { A };
        let grown_from = if value.contains(self.target) {
            Some(self.target)
        } else if value.contains(other) {
            Some(other)
        } else {
            None
        };
        let prior = match grown_from {
            // The reset landed (or had already): the base is what the field
            // held since; on the first value after the reset, the reset itself.
            Some(c) if c == self.target => {
                if self.landed { self.last.clone() } else { self.target.to_string() }
            }
            // Grown from the other sentinel while the last reset is waiting:
            // that reset never landed, and the field holds what it held.
            Some(c) if !self.landed => {
                if self.last.contains(c) { self.last.clone() } else { c.to_string() }
            }
            // The other sentinel although the last reset was seen to land: the
            // view holds a field this tracker did not ask for (a new session
            // behind an old field). Take the view's word for it.
            Some(c) => {
                self.target = c;
                if self.last.contains(c) { self.last.clone() } else { c.to_string() }
            }
            // No sentinel at all: it was deleted. A field the reset emptied is
            // the common case (Backspace on the bare sentinel); a reset that
            // did not land would need several deletions in one edit.
            None => {
                if self.landed { self.last.clone() } else { self.target.to_string() }
            }
        };
        if grown_from == Some(self.target) || grown_from.is_none() {
            self.landed = true;
        }
        let (backspaces, added) = diff(&prior, value);
        if composing {
            // Nothing is sent: what composes is shown, and the base stays.
            self.last = prior;
            self.preedit = added;
            self.composed = value.to_string();
            return Vec::new();
        }
        self.preedit.clear();
        self.composed.clear();
        self.last = value.to_string();
        // Ask for a fresh reset when the field holds more than the sentinel it
        // was asked for: the other one, once this one was seen to land.
        if self.landed && value != self.target.to_string() {
            self.target = if self.target == A { B } else { A };
            self.landed = false;
        }
        let mut out = Vec::new();
        if backspaces > 0 {
            out.push(Edit::Backspace(backspaces));
        }
        let mut text = String::new();
        for ch in added.chars() {
            match ch {
                '\n' | '\r' => {
                    if !text.is_empty() {
                        out.push(Edit::Text(std::mem::take(&mut text)));
                    }
                    out.push(Edit::Enter);
                }
                c => text.push(c),
            }
        }
        if !text.is_empty() {
            out.push(Edit::Text(text));
        }
        out
    }

    /// The composition was abandoned (focus left, the screen went away).
    pub fn cancel(&mut self) {
        self.preedit.clear();
        self.composed.clear();
    }

    /// The field stopped composing without an edit of its own (an input
    /// method committed in place, the action key committed it): what it
    /// composed is the field's text now. Answers its edits, as
    /// [`Field::input`] would for that value; none when nothing composes.
    pub fn commit_held(&mut self) -> Vec<Edit> {
        if !self.composing() {
            return Vec::new();
        }
        let value = std::mem::take(&mut self.composed);
        self.input(&value, false)
    }
}

/// What turns `prior` into `value` at the end of a line: Backspaces for what
/// was deleted (a sentinel deleted is a Backspace past the field's own text,
/// so one in the terminal too), then the text added. Sentinels are never text.
fn diff(prior: &str, value: &str) -> (usize, String) {
    let p: Vec<char> = prior.chars().filter(|c| !is_sentinel(*c)).collect();
    let v: Vec<char> = value.chars().filter(|c| !is_sentinel(*c)).collect();
    let common = p.iter().zip(&v).take_while(|(a, b)| a == b).count();
    let sentinels = |s: &str| s.chars().filter(|c| is_sentinel(*c)).count();
    let backspaces = (p.len() - common) + sentinels(prior).saturating_sub(sentinels(value));
    (backspaces, v[common..].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A view that writes every reset back before the next key (a slow typist).
    fn slow(f: &mut Field, typed: &str, composing: bool) -> Vec<Edit> {
        let base = f.reset().unwrap_or_default();
        f.input(&format!("{base}{typed}"), composing)
    }

    #[test]
    fn typing_and_backspace_against_the_sentinel() {
        let mut f = Field::new();
        assert_eq!(slow(&mut f, "a", false), vec![Edit::Text("a".into())]);
        assert_eq!(f.input("", false), vec![Edit::Backspace(1)], "the sentinel deleted is one Backspace");
        // Autocorrect or a swipe word arrives whole.
        assert_eq!(slow(&mut f, "hello ", false), vec![Edit::Text("hello ".into())]);
        // A caret moved before the sentinel still types.
        let r = f.reset().unwrap();
        assert_eq!(f.input(&format!("x{r}"), false), vec![Edit::Text("x".into())]);
        assert_eq!(slow(&mut f, "ls\n", false), vec![Edit::Text("ls".into()), Edit::Enter]);
        assert_eq!(slow(&mut f, "\n", false), vec![Edit::Enter]);
        let r = f.reset().unwrap();
        assert_eq!(f.input(&r, false), vec![], "the view's reset is no edit");
    }

    #[test]
    fn resets_alternate_between_the_two_sentinels() {
        let mut f = Field::new();
        assert_eq!(f.reset().as_deref(), Some(SENTINEL));
        slow(&mut f, "a", false);
        assert_eq!(f.reset().as_deref(), Some(SENTINEL_B));
        slow(&mut f, "b", false);
        assert_eq!(f.reset().as_deref(), Some(SENTINEL));
    }

    /// Exact drops a reset that does not answer the newest edit: the field
    /// keeps what was typed, and each later value holds it all. Each key is
    /// sent once (BUG-02: `echo hello world` arrived as `echo hello  woorlld`).
    #[test]
    fn a_reset_that_never_landed_sends_each_key_once() {
        let mut f = Field::new();
        let z = SENTINEL;
        let mut sent = String::new();
        let mut typed = String::new();
        for ch in "echo hello world".chars() {
            typed.push(ch);
            for e in f.input(&format!("{z}{typed}"), false) {
                match e {
                    Edit::Text(t) => sent.push_str(&t),
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(sent, "echo hello world");
        // Backspaces on that field are heard one by one, then the reset lands.
        assert_eq!(f.input(&format!("{z}echo hello worl"), false), vec![Edit::Backspace(1)]);
        let r = f.reset().unwrap();
        assert_eq!(r, SENTINEL_B);
        assert_eq!(f.input(&format!("{r}d"), false), vec![Edit::Text("d".into())]);
        // The emptied field's Backspace: the reset landed, then the sentinel went.
        let r = f.reset().unwrap();
        f.input(&r, false);
        assert_eq!(f.input("", false), vec![Edit::Backspace(1)]);
    }

    /// Some resets land and some do not, in any order a phone produces.
    #[test]
    fn landed_and_dropped_resets_interleaved() {
        let mut f = Field::new();
        let mut native = SENTINEL.to_string();
        let mut sent = String::new();
        let apply = |f: &mut Field, native: &mut String, sent: &mut String| {
            for e in f.input(native, false) {
                match e {
                    Edit::Text(t) => sent.push_str(&t),
                    Edit::Backspace(n) => {
                        for _ in 0..n {
                            sent.pop();
                        }
                    }
                    Edit::Enter => sent.push('\n'),
                }
            }
        };
        // The pattern of which resets land: the third, fifth and sixth are dropped.
        let lands = [true, true, false, true, false, false, true, true, false, true];
        for (i, ch) in "abcdefghij".chars().enumerate() {
            native.push(ch);
            apply(&mut f, &mut native, &mut sent);
            if lands[i] {
                native = f.reset().unwrap();
            }
        }
        assert_eq!(sent, "abcdefghij");
        // A Backspace on whatever the field holds deletes one character.
        native.pop();
        apply(&mut f, &mut native, &mut sent);
        assert_eq!(sent, "abcdefghi");
    }

    /// Autocorrect replaces a word the field still holds: the difference only.
    #[test]
    fn a_correction_of_text_the_field_holds_sends_the_difference() {
        let mut f = Field::new();
        let z = SENTINEL;
        f.input(&format!("{z}h"), false);
        f.input(&format!("{z}he"), false);
        f.input(&format!("{z}hel"), false);
        f.input(&format!("{z}helo"), false);
        assert_eq!(f.input(&format!("{z}hello "), false), vec![Edit::Backspace(1), Edit::Text("lo ".into())]);
    }

    #[test]
    fn a_composition_is_held_then_sent_whole() {
        let mut f = Field::new();
        for step in ["に", "にほ", "にほん"] {
            // While it composes the view leaves the field as the keyboard has it.
            assert!(f.input(&format!("{SENTINEL}{step}"), true).is_empty());
            assert_eq!(f.preedit(), step);
            assert!(f.composing());
            assert_eq!(f.reset(), None, "the view leaves a composition alone");
        }
        assert_eq!(f.input(&format!("{SENTINEL}日本"), false), vec![Edit::Text("日本".into())]);
        assert!(!f.composing());
        // An abandoned composition sends nothing.
        slow(&mut f, "한", true);
        f.cancel();
        assert_eq!(f.preedit(), "");
        let r = f.reset().unwrap();
        assert_eq!(f.input(&r, false), vec![]);
    }

    /// A new session behind a field that holds the other sentinel follows it.
    #[test]
    fn a_field_holding_the_other_sentinel_is_followed() {
        let mut f = Field::new();
        assert_eq!(f.input(&format!("{SENTINEL_B}x"), false), vec![Edit::Text("x".into())]);
        let r = f.reset().unwrap();
        assert_eq!(f.input(&format!("{r}y"), false), vec![Edit::Text("y".into())]);
    }
}
