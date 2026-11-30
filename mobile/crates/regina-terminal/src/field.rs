//! The soft keyboard, through a text field.
//!
//! A phone keyboard types into a focused text field, not into a canvas (on
//! Android Exact hands keys only to a focused field), and it sends text,
//! corrections and input-method compositions rather than key presses. So the
//! terminal screen keeps a small field focused (mobile/DESIGN.md's input
//! field above the accessory bar) whose value is never the input line
//! itself: it holds [`SENTINEL`] between edits, so Backspace on it always has
//! something to delete and is always heard. Each `input` event's value is
//! compared with the sentinel: what was deleted becomes Backspaces, what was
//! added becomes typed text. While an input method composes (`isComposing`),
//! nothing is sent: the composing text is shown at the cursor
//! ([`Field::preedit`]) and sent whole when it is committed. After every
//! non-composing edit the view writes the sentinel back into the field.

/// What the field holds between edits: one zero-width space, invisible,
/// deletable, and never part of what is typed.
pub const SENTINEL: &str = "\u{200B}";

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    preedit: String,
}

impl Field {
    /// Nothing composing.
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

    /// The field's value changed to `value`; `composing` is the input event's
    /// `isComposing`. Returns the edits to send, in order. When it returns
    /// with nothing composing the view sets the field back to [`SENTINEL`].
    pub fn input(&mut self, value: &str, composing: bool) -> Vec<Edit> {
        // Where the sentinel went: an edit before it (the caret moved) and after it are both typed text.
        let (before, after, kept) = match value.find(SENTINEL) {
            Some(at) => (&value[..at], &value[at + SENTINEL.len()..], true),
            None => ("", value, false),
        };
        let added = format!("{before}{after}");
        if composing {
            self.preedit = added;
            return Vec::new();
        }
        self.preedit.clear();
        let mut out = Vec::new();
        if !kept {
            // The sentinel was deleted: one Backspace, plus one for every
            // character a "delete word" took with it (none here: only the
            // sentinel was there to delete).
            out.push(Edit::Backspace(1));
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
                '\u{200B}' => {}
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(after: &str) -> String {
        format!("{SENTINEL}{after}")
    }

    #[test]
    fn typing_and_backspace_against_the_sentinel() {
        let mut f = Field::new();
        assert_eq!(f.input(&s("a"), false), vec![Edit::Text("a".into())]);
        assert_eq!(f.input("", false), vec![Edit::Backspace(1)], "the sentinel deleted is one Backspace");
        // Autocorrect or a swipe word arrives whole.
        assert_eq!(f.input(&s("hello "), false), vec![Edit::Text("hello ".into())]);
        // A caret moved before the sentinel still types.
        assert_eq!(f.input(&format!("x{SENTINEL}"), false), vec![Edit::Text("x".into())]);
        assert_eq!(f.input(&s("ls\n"), false), vec![Edit::Text("ls".into()), Edit::Enter]);
        assert_eq!(f.input(&s("\n"), false), vec![Edit::Enter]);
        assert_eq!(f.input(SENTINEL, false), vec![], "the view's reset is no edit");
    }

    #[test]
    fn a_composition_is_held_then_sent_whole() {
        let mut f = Field::new();
        for step in ["に", "にほ", "にほん"] {
            assert!(f.input(&s(step), true).is_empty());
            assert_eq!(f.preedit(), step);
            assert!(f.composing());
        }
        assert_eq!(f.input(&s("日本"), false), vec![Edit::Text("日本".into())]);
        assert!(!f.composing());
        // An abandoned composition sends nothing.
        f.input(&s("한"), true);
        f.cancel();
        assert_eq!(f.preedit(), "");
        assert_eq!(f.input(SENTINEL, false), vec![]);
    }
}
