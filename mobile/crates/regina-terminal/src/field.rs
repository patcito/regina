//! The soft keyboard, through a text field.
//!
//! A phone keyboard types into a focused text field, not into a canvas (on
//! Android Exact hands keys only to a focused field), and it sends text,
//! corrections and input-method compositions rather than key presses. So the
//! terminal screen keeps an invisible field focused (mobile/DESIGN.md, the
//! terminal's input) whose value is never the input line itself: between edits
//! it holds a stock of sentinels ([`STOCK`] invisible, deletable characters),
//! so Backspace on it always has something to delete and is always heard.
//! While an input method composes (`isComposing`), what it composes is sent
//! as it is typed: a phone keyboard composes every Latin word (it ignores
//! `TYPE_TEXT_FLAG_NO_SUGGESTIONS`), and holding it back would put each word
//! on the wire a space late, so an ASCII composition goes key by key through
//! the same path as typed keys. Anything else (a CJK word, an accented letter)
//! is held: it is shown at the cursor ([`Field::preedit`]) and sent when it is
//! committed, as the difference from what went live.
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
//!
//! **A field that ran out of sentinels is refilled with a command.** On a
//! phone the write-back above can land never, for the whole life of a focus:
//! the field then keeps the typed text, and when a Backspace deletes the last
//! sentinel the field is `""` — and an empty field gives the keyboard nothing
//! to delete, so it sends no edit, and every later Backspace is silently lost
//! (the owner's Pixel, mobile/README.md "The terminal", the Backspace bug).
//! Exact hands Android no key event for that (the field's own `EditText`
//! takes it), so the app cannot hear it either. The fix is to never let the
//! field stay empty: [`Field::restock`] says what the view must write back
//! with `setRangeText`, which is a command and lands where a value does not.
//! The stock is [`STOCK`] sentinels so a burst of Backspaces arriving before
//! that restock lands still has something to delete each time.

/// What one sentinel is: a zero-width space, invisible, deletable, and never
/// part of what is typed.
pub const SENTINEL: &str = "\u{200B}";
/// The other sentinel (a word joiner, zero-width and a grapheme of its own as
/// U+200B is): resets alternate between the two.
pub const SENTINEL_B: &str = "\u{2060}";
/// How many sentinels the field holds between edits. One would do when the
/// view's write-back lands; four leave a burst of Backspaces something to
/// delete while the restock travels.
pub const STOCK: usize = 4;

const A: char = '\u{200B}';
const B: char = '\u{2060}';

/// The stock of sentinel `c`: what the field holds between edits, and what a
/// reset asks for.
fn stock(c: char) -> String {
    c.to_string().repeat(STOCK)
}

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
    /// Text the keyboard put in at once that is a paste ([`is_paste`]): its
    /// clipboard panel, its suggestion strip's clip, the field's own Paste.
    Paste(String),
}

/// From this many characters, text one edit adds in one piece is a paste.
/// Typing adds a character an edit; autocorrect and a swiped word add a word;
/// Android names neither a paste (Exact's field reports every insertion as
/// `insertText`), so the size and the line breaks tell it.
pub const PASTE_MIN_CHARS: usize = 32;

/// Whether text one edit added (not while it composes) is a paste: it holds
/// a line break or a tab (a person's Enter is its own edit, and a keyboard
/// never types a tab), or it is longer than any word a keyboard commits.
/// Typed as keys, a pasted line break pressed Enter and ran each line, and a
/// bracketed paste never reached the program.
pub fn is_paste(added: &str) -> bool {
    // One character is a key, a line break included (Enter).
    added.chars().nth(1).is_some() && (added.contains(['\n', '\r', '\t']) || added.chars().count() >= PASTE_MIN_CHARS)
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
    /// An input method is composing: the view writes nothing back into the
    /// field until it is done (a write restarts the keyboard and drops it).
    /// A composition of ASCII is still sent as it is typed.
    ime: bool,
}

impl Default for Field {
    fn default() -> Self {
        Field { preedit: String::new(), target: A, landed: true, last: stock(A), composed: String::new(), ime: false }
    }
}

impl Field {
    /// Nothing composing; the view holds the stock of [`SENTINEL`].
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
    /// `None` while an input method composes (the composition is the field's,
    /// and a write would restart the keyboard and drop it).
    pub fn reset(&self) -> Option<String> {
        (!self.composing() && !self.ime).then(|| stock(self.target))
    }

    /// What the view must write into the field with a command (`setRangeText`)
    /// because the field no longer holds a sentinel at all — a Backspace
    /// deleted the last one, or the keyboard emptied it. An empty field gives
    /// the keyboard nothing to delete, so without this every later Backspace
    /// is lost. `None` when the field holds something (the value write-back
    /// above is enough), or while an input method composes.
    pub fn restock(&self) -> Option<String> {
        (!self.composing() && !self.ime && self.last.is_empty()).then(|| stock(self.target))
    }

    /// The field's value changed to `value`; `composing` is the input event's
    /// `isComposing`. Returns the edits to send, in order. The view then
    /// writes [`Field::reset`] back into the field.
    pub fn input(&mut self, value: &str, composing: bool) -> Vec<Edit> {
        // A held composition (a CJK word) this edit commits is the input
        // method's text, however long: never a paste.
        let ends_held = !self.preedit.is_empty();
        self.ime = composing;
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
                if self.landed { self.last.clone() } else { stock(c) }
            }
            // Grown from the other sentinel while the last reset is waiting:
            // that reset never landed, and the field holds what it held.
            Some(c) if !self.landed => {
                if self.last.contains(c) { self.last.clone() } else { stock(c) }
            }
            // The other sentinel although the last reset was seen to land: the
            // view holds a field this tracker did not ask for (a new session
            // behind an old field). Take the view's word for it, with the one
            // sentinel it shows: nothing here says a stock was written. Not
            // while an input method composes: that bookkeeping waits for the
            // composition to end, as a view write would drop it.
            Some(c) => {
                if !composing {
                    self.target = c;
                }
                if self.last.contains(c) { self.last.clone() } else { c.to_string() }
            }
            // No sentinel at all: they were all deleted, and the field held
            // what this side last saw (`reset` and the restock wrote a stock,
            // see `restock`). Taking `last` is what makes a Backspace on the
            // emptied field exactly one deletion, whatever came before.
            None => self.last.clone(),
        };
        if grown_from == Some(self.target) || grown_from.is_none() {
            self.landed = true;
        }
        let (backspaces, added) = diff(&prior, value);
        if composing && !(self.preedit.is_empty() && is_live_text(&added)) {
            // Not live-safe (a CJK word, an accented letter), or a composition
            // already on hold: nothing is sent, what composes is shown, and the
            // base stays — what went live before is already in `last`.
            self.last = prior;
            self.preedit = added;
            self.composed = value.to_string();
            return Vec::new();
        }
        // A plain edit, or an ASCII composition: it goes as it is typed.
        self.preedit.clear();
        self.composed.clear();
        self.last = value.to_string();
        // Ask for a fresh reset when the field holds more than the stock it
        // was asked for: the other one, once this one was seen to land. Not
        // while an input method composes: a write would drop the composition.
        if !self.ime && self.landed && value != stock(self.target) {
            self.target = if self.target == A { B } else { A };
            self.landed = false;
        }
        let mut out = Vec::new();
        if backspaces > 0 {
            out.push(Edit::Backspace(backspaces));
        }
        if !composing && !ends_held && is_paste(&added) {
            out.push(Edit::Paste(added));
            return out;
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
        self.ime = false;
    }

    /// The field stopped composing without an edit of its own (an input
    /// method committed in place, the action key committed it): what it
    /// composed is the field's text now. Answers its edits, as
    /// [`Field::input`] would for that value; none when nothing composes.
    pub fn commit_held(&mut self) -> Vec<Edit> {
        if !self.composing() {
            // A live composition was sent as it was typed: nothing is held,
            // and the key that ends it lets the view write the field again.
            self.ime = false;
            return Vec::new();
        }
        let value = std::mem::take(&mut self.composed);
        self.input(&value, false)
    }
}

/// Whether what a composition adds can go out as it is typed: printable
/// ASCII (a space included — every key is one the terminal shows as it is,
/// with no commit to wait for). Nothing added (a deletion) is live too.
fn is_live_text(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

/// What turns `prior` into `value` at the end of a line: Backspaces for what
/// was deleted, then the text added. Sentinels are never text: deleting them
/// is a Backspace past the field's own text, and one edit that deletes only
/// sentinels is ONE Backspace however many went. Gboard deletes a run of
/// zero-width characters as one: a single Backspace after a committed word
/// took three sentinels out of the stock at once, and counting each one sent
/// three DELs (the owner's "backspace eats the word", measured on the
/// emulator: `AAA` -> `` in one edit).
fn diff(prior: &str, value: &str) -> (usize, String) {
    let p: Vec<char> = prior.chars().filter(|c| !is_sentinel(*c)).collect();
    let v: Vec<char> = value.chars().filter(|c| !is_sentinel(*c)).collect();
    let common = p.iter().zip(&v).take_while(|(a, b)| a == b).count();
    let sentinels = |s: &str| s.chars().filter(|c| is_sentinel(*c)).count();
    let text = p.len() - common;
    let backspaces = if text > 0 { text } else { sentinels(prior).saturating_sub(sentinels(value)).min(1) };
    (backspaces, v[common..].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phone's field as the keyboard leaves it, and what the view does
    /// with the app's answers. `lands` is whether the value write-back (the
    /// input's `value=field`) applies at all: on the owner's Pixel it never
    /// does for the life of one focus, and the field keeps what was typed.
    struct Phone {
        native: String,
        lands: bool,
    }

    impl Phone {
        fn new(f: &Field) -> Phone {
            Phone { native: f.reset().unwrap(), lands: true }
        }

        /// One key typed at the end of the field.
        fn type_text(&mut self, f: &mut Field, text: &str, composing: bool) -> Vec<Edit> {
            self.native.push_str(text);
            self.edits(f, composing)
        }

        /// One Backspace: the last grapheme of what the field holds goes.
        fn backspace(&mut self, f: &mut Field) -> Vec<Edit> {
            self.native.pop();
            self.edits(f, false)
        }

        fn edits(&mut self, f: &mut Field, composing: bool) -> Vec<Edit> {
            let edits = f.input(&self.native, composing);
            self.write_back(f);
            edits
        }

        /// After an answer: the reset when this phone applies it, then the
        /// restock command (`setRangeText`), which lands on every phone.
        fn write_back(&mut self, f: &mut Field) {
            if self.lands
                && let Some(r) = f.reset()
            {
                self.native = r;
            }
            if let Some(r) = f.restock() {
                self.native = r;
            }
        }
    }

    /// A view that writes every reset back before the next key (a slow typist).
    fn slow(f: &mut Field, typed: &str, composing: bool) -> Vec<Edit> {
        let base = f.reset().unwrap_or_default();
        f.input(&format!("{base}{typed}"), composing)
    }

    #[test]
    fn typing_and_backspace_against_the_sentinels() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        assert_eq!(p.type_text(&mut f, "a", false), vec![Edit::Text("a".into())]);
        assert_eq!(f.reset(), Some(stock(B)), "the sentinels come back as the other one");
        assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)], "a sentinel deleted is one Backspace");
        // Autocorrect or a swipe word arrives whole.
        assert_eq!(p.type_text(&mut f, "hello ", false), vec![Edit::Text("hello ".into())]);
        // A caret moved before the sentinels still types.
        let r = f.reset().unwrap();
        assert_eq!(f.input(&format!("x{r}"), false), vec![Edit::Text("x".into())]);
        assert_eq!(slow(&mut f, "\n", false), vec![Edit::Enter]);
        let r = f.reset().unwrap();
        assert_eq!(f.input(&r, false), vec![], "the view's reset is no edit");
    }

    #[test]
    fn resets_alternate_between_the_two_sentinels() {
        let mut f = Field::new();
        assert_eq!(f.reset(), Some(stock(A)));
        slow(&mut f, "a", false);
        assert_eq!(f.reset(), Some(stock(B)));
        slow(&mut f, "b", false);
        assert_eq!(f.reset(), Some(stock(A)));
    }

    /// Exact drops a reset that does not answer the newest edit: the field
    /// keeps what was typed, and each later value holds it all. Each key is
    /// sent once (BUG-02: `echo hello world` arrived as `echo hello  woorlld`).
    #[test]
    fn a_reset_that_never_landed_sends_each_key_once() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        p.lands = false;
        let mut sent = String::new();
        for ch in "echo hello world".chars() {
            for e in p.type_text(&mut f, &ch.to_string(), false) {
                match e {
                    Edit::Text(t) => sent.push_str(&t),
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(sent, "echo hello world");
        // Backspaces on that field are heard one by one, until it runs out of
        // sentinels: the restock brings them back, so that is heard too.
        assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)]);
        assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)]);
        // A reset that lands again after all that is no edit of its own.
        p.lands = true;
        let r = f.reset().unwrap();
        assert_eq!(f.input(&r, false), vec![], "{r:?}");
    }

    /// Some resets land and some do not, in any order a phone produces.
    #[test]
    fn landed_and_dropped_resets_interleaved() {
        let mut f = Field::new();
        let mut native = stock(A);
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
                    Edit::Paste(t) => sent.push_str(&t),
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
        let z = f.reset().unwrap();
        f.input(&format!("{z}h"), false);
        f.input(&format!("{z}he"), false);
        f.input(&format!("{z}hel"), false);
        f.input(&format!("{z}helo"), false);
        assert_eq!(f.input(&format!("{z}hello "), false), vec![Edit::Backspace(1), Edit::Text("lo ".into())]);
    }

    #[test]
    fn a_composition_is_held_then_sent_whole() {
        let mut f = Field::new();
        let z = f.reset().unwrap();
        for step in ["に", "にほ", "にほん"] {
            // While it composes the view leaves the field as the keyboard has it.
            assert!(f.input(&format!("{z}{step}"), true).is_empty());
            assert_eq!(f.preedit(), step);
            assert!(f.composing());
            assert_eq!(f.reset(), None, "the view leaves a composition alone");
        }
        assert_eq!(f.input(&format!("{z}日本"), false), vec![Edit::Text("日本".into())]);
        assert!(!f.composing());
        // An abandoned composition sends nothing.
        slow(&mut f, "한", true);
        f.cancel();
        assert_eq!(f.preedit(), "");
        let r = f.reset().unwrap();
        assert_eq!(f.input(&r, false), vec![]);
    }

    /// Gboard composes every Latin word (it ignores
    /// `TYPE_TEXT_FLAG_NO_SUGGESTIONS`). The composition is sent as it is
    /// typed, so a word is on the wire key by key and never waits for its
    /// space. This test used to assert the opposite: an ASCII composition
    /// sent nothing until it was committed.
    #[test]
    fn gboard_composing_a_word_sends_each_letter_as_it_composes() {
        let mut f = Field::new();
        let z = f.reset().unwrap();
        assert_eq!(f.input(&format!("{z}t"), true), vec![Edit::Text("t".into())]);
        assert_eq!(f.input(&format!("{z}th"), true), vec![Edit::Text("h".into())]);
        assert_eq!(f.input(&format!("{z}the"), true), vec![Edit::Text("e".into())]);
        assert_eq!(f.preedit(), "", "a live composition is not a mark");
        assert!(!f.composing());
        assert_eq!(f.reset(), None, "the view leaves a composing field alone");
        assert_eq!(f.restock(), None);
        // Its commit is the difference from what went live: the space.
        assert_eq!(f.input(&format!("{z}the "), false), vec![Edit::Text(" ".into())]);
        assert!(f.reset().is_some(), "and the view writes the field again");
    }

    /// Autocorrect: the word went live, and the commit takes back only what
    /// differs. Gboard re-marking the word it just sent, same text, is no
    /// edit at all.
    #[test]
    fn a_live_composition_is_reconciled_when_autocorrect_commits() {
        let mut f = Field::new();
        let z = f.reset().unwrap();
        for step in ["t", "te", "teh"] {
            f.input(&format!("{z}{step}"), true);
        }
        assert_eq!(f.input(&format!("{z}the "), false), vec![Edit::Backspace(2), Edit::Text("he ".into())]);
        assert_eq!(f.input(&format!("{z}the "), true), vec![], "the same word marked again is no edit");
        assert!(!f.composing());
    }

    /// A deletion inside a live composition is heard at once, as typed.
    #[test]
    fn a_backspace_inside_a_live_composition_is_sent_at_once() {
        let mut f = Field::new();
        let z = f.reset().unwrap();
        assert_eq!(f.input(&format!("{z}hel"), true), vec![Edit::Text("hel".into())]);
        assert_eq!(f.input(&format!("{z}he"), true), vec![Edit::Backspace(1)]);
        assert_eq!(f.reset(), None);
    }

    /// ASCII goes live until the composition turns non-ASCII: from there it
    /// is held (preedit shown, nothing sent), and the commit takes back what
    /// went live and sends the composed text.
    #[test]
    fn a_composition_that_turns_non_ascii_is_held_from_there() {
        let mut f = Field::new();
        let z = f.reset().unwrap();
        assert_eq!(f.input(&format!("{z}n"), true), vec![Edit::Text("n".into())]);
        assert_eq!(f.input(&format!("{z}ni"), true), vec![Edit::Text("i".into())]);
        assert_eq!(f.input(&format!("{z}に"), true), vec![], "non-ASCII is held");
        assert_eq!(f.preedit(), "に");
        assert_eq!(f.reset(), None);
        assert_eq!(f.input(&format!("{z}に"), false), vec![Edit::Backspace(2), Edit::Text("に".into())]);
        assert!(!f.composing());
    }

    /// The per-key work of a composition does not grow with the line: on the
    /// owner's Pixel the view's resets never land for the life of a focus, so
    /// the value handed back holds everything typed. 5000 composing keys are
    /// each one character on the wire, and the last of them still costs well
    /// under a millisecond.
    #[test]
    fn per_key_work_does_not_depend_on_the_length_of_the_line() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        p.lands = false;
        let line: String = "abcdefghij".chars().cycle().take(5000).collect();
        let mut last_100: Vec<std::time::Duration> = Vec::new();
        for (i, ch) in line.chars().enumerate() {
            let s = ch.to_string();
            let started = std::time::Instant::now();
            let edits = p.type_text(&mut f, &s, true);
            let took = started.elapsed();
            if i + 100 >= line.chars().count() {
                last_100.push(took);
            }
            assert_eq!(edits, vec![Edit::Text(s)], "key {i} is one character, whatever came before");
        }
        assert_eq!(p.native.chars().count(), STOCK + 5000, "the field kept every key");
        last_100.sort();
        let median = last_100[last_100.len() / 2];
        assert!(median < std::time::Duration::from_millis(1), "the 5000th key took {median:?}");
    }

    /// Gboard's Backspace on a field of zero-width sentinels can take several
    /// at once (recorded on the emulator: `this is`, four Backspaces, the
    /// third one turned `AAA` into `` and sent three DELs, so the line lost
    /// `is ` and the `s` of `this`). One edit that deletes only sentinels is
    /// one Backspace; text deleted is still one per character.
    #[test]
    fn one_backspace_that_takes_several_sentinels_is_one_del() {
        let mut f = Field::new();
        // The recorded values, A for U+200B.
        let z = |n: usize| SENTINEL.repeat(n);
        assert_eq!(f.input(&format!("{}s", z(4)), true), vec![Edit::Text("s".into())]);
        assert_eq!(f.input(&z(4), false), vec![Edit::Backspace(1)]);
        assert_eq!(f.input(&z(3), false), vec![Edit::Backspace(1)]);
        assert_eq!(f.input("", false), vec![Edit::Backspace(1)], "three sentinels in one edit");
        assert_eq!(f.restock(), Some(stock(f.target)));
        assert_eq!(f.input(&z(4), false), vec![], "the restock landing is no edit");
        // Text deleted in one edit is still a Backspace per character.
        let r = f.reset().unwrap();
        f.input(&format!("{r}abc"), false);
        assert_eq!(f.input(&r, false), vec![Edit::Backspace(3)]);
    }

    /// The owner: "pasting by pressing the clipboard icon on the Android
    /// keyboard does not do anything". Gboard's clipboard panel, its
    /// suggestion strip's clip and the field's own Paste all commit the
    /// clip into the field in one edit (recorded on the emulator with
    /// Gboard: the clip arrived whole, as `insertText`). Typed as keys, each
    /// line break pressed Enter and ran half a command. It is a paste.
    #[test]
    fn text_the_keyboard_commits_in_one_piece_with_a_line_break_is_a_paste() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        let clip = "Last login: Sat Nov 29 09:12 on ttys002\n\n~/deploys \u{276f} abc";
        assert_eq!(p.type_text(&mut f, clip, false), vec![Edit::Paste(clip.into())]);
        // Typing goes on as keys after it, against what the field now holds.
        assert_eq!(p.type_text(&mut f, "x", false), vec![Edit::Text("x".into())]);
        // A field whose resets never land holds the clip and more: only what
        // the next edit adds is sent.
        p.lands = false;
        assert_eq!(p.type_text(&mut f, "echo a\necho b", false), vec![Edit::Paste("echo a\necho b".into())]);
        assert_eq!(p.type_text(&mut f, "y", false), vec![Edit::Text("y".into())]);
        assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)]);
    }

    /// One line, long enough that no keyboard commits it as a word, is a
    /// paste too; a word, a corrected word, Enter and a tab key are not.
    #[test]
    fn a_long_single_line_is_a_paste_and_a_word_is_not() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        let line = "git log --oneline --graph --decorate --all";
        assert!(line.chars().count() >= PASTE_MIN_CHARS);
        assert_eq!(p.type_text(&mut f, line, false), vec![Edit::Paste(line.into())]);
        assert_eq!(p.type_text(&mut f, "hello ", false), vec![Edit::Text("hello ".into())], "a swiped word");
        assert_eq!(p.type_text(&mut f, "\n", false), vec![Edit::Enter], "Enter alone is a key");
        assert_eq!(p.type_text(&mut f, "a\tb", false), vec![Edit::Paste("a\tb".into())], "a keyboard types no tab");
        assert!(!is_paste(""));
        assert!(!is_paste("\t"));
        assert!(!is_paste(&"x".repeat(PASTE_MIN_CHARS - 1)));
        assert!(is_paste(&"x".repeat(PASTE_MIN_CHARS)));
    }

    /// What composes is the input method's text, never a paste: a live ASCII
    /// word as it is typed, and a held CJK sentence when it commits, however
    /// long.
    #[test]
    fn a_composition_and_its_commit_are_never_a_paste() {
        let mut f = Field::new();
        let z = f.reset().unwrap();
        let long = "a".repeat(PASTE_MIN_CHARS + 4);
        assert_eq!(f.input(&format!("{z}{long}"), true), vec![Edit::Text(long.clone())]);
        let mut f = Field::new();
        let z = f.reset().unwrap();
        let sentence = "きょうはいいてんきですね、さんぽにいきましょう。あしたもはれるといいですね";
        assert!(f.input(&format!("{z}{sentence}"), true).is_empty());
        let committed = "今日はいい天気ですね、散歩に行きましょう。明日も晴れるといいですね。本当に";
        assert!(committed.chars().count() >= PASTE_MIN_CHARS);
        assert_eq!(f.input(&format!("{z}{committed}"), false), vec![Edit::Text(committed.into())]);
    }

    /// A new session behind a field that holds the other sentinel follows it.
    #[test]
    fn a_field_holding_the_other_sentinel_is_followed() {
        let mut f = Field::new();
        assert_eq!(f.input(&format!("{SENTINEL_B}x"), false), vec![Edit::Text("x".into())]);
        let r = f.reset().unwrap();
        assert_eq!(f.input(&format!("{r}y"), false), vec![Edit::Text("y".into())]);
    }

    /// The root cause of the owner's Backspace bug: a phone that never applies
    /// the app's value leaves the field empty once the sentinels are gone, and
    /// an empty field gives the keyboard nothing to delete, so no edit is told
    /// and every later Backspace is lost. The restock answers it.
    #[test]
    fn an_emptied_field_asks_for_a_restock() {
        let mut f = Field::new();
        let mut native = f.reset().unwrap();
        let mut emptied = false;
        for _ in 0..STOCK {
            native.pop();
            assert_eq!(f.input(&native, false), vec![Edit::Backspace(1)]);
            match f.restock() {
                Some(stock) => {
                    emptied = true;
                    assert_eq!(native, "", "the restock is asked for an emptied field");
                    native = stock;
                    // The view's command is one more input event, and no edit.
                    assert_eq!(f.input(&native, false), vec![]);
                    assert_eq!(f.restock(), None, "with the stock back there is nothing to restock");
                }
                None => assert!(!native.is_empty()),
            }
        }
        assert!(emptied, "the last sentinel deleted leaves nothing, and the stock comes back");
        assert_eq!(native.chars().count(), STOCK);
    }

    /// A burst faster than the restock: three Backspaces arrive before the
    /// view has written the stock back (a held key repeats faster than a
    /// command lands). The stock is what makes each of them heard; one
    /// sentinel would leave the second tap on an empty field, and lost.
    #[test]
    fn backspaces_that_arrive_before_the_restock_are_each_heard() {
        let mut f = Field::new();
        let mut native = f.reset().unwrap();
        for tap in 1..=3 {
            native.pop();
            assert_eq!(f.input(&native, false), vec![Edit::Backspace(1)], "tap {tap}");
            assert!(f.restock().is_none(), "tap {tap}: the field still has sentinels to delete");
        }
    }

    /// The owner's burst: ten Backspaces on a field whose value write-back
    /// never lands, some resets late or never, every one exactly one DEL.
    #[test]
    fn ten_backspaces_on_a_field_whose_resets_never_land_send_ten_dels() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        p.lands = false;
        for _ in 0..10 {
            assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)]);
        }
        // The same, with the resets landing late or never in between.
        for (i, land) in [true, false, false, true, false, true, false, false, true, false].into_iter().enumerate() {
            p.lands = land;
            assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)], "tap {}", i + 11);
        }
    }

    /// Every character of a line typed and then deleted one Backspace at a
    /// time is one deletion, however the sentinels are refilled.
    #[test]
    fn deleting_a_whole_typed_line_is_one_backspace_per_character() {
        let mut f = Field::new();
        let mut p = Phone::new(&f);
        p.lands = false;
        let line = "this is a test ok";
        for ch in line.chars() {
            assert!(matches!(p.type_text(&mut f, &ch.to_string(), false).as_slice(), [Edit::Text(_)]));
        }
        for _ in 0..line.chars().count() + STOCK + 6 {
            assert_eq!(p.backspace(&mut f), vec![Edit::Backspace(1)]);
        }
    }
}
