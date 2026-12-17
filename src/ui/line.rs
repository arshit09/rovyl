//! One line of editable text: the caret, the selection, and the keys every Windows text box answers.
//!
//! Kept apart from the widgets that draw it so the rules can be tested without a window. A field
//! that handled only typing and a plain Backspace looked like a text box and then ignored
//! Ctrl+Backspace, Ctrl+A and the clipboard — every one of which works in every other box on the
//! system, so their absence read as the field being broken rather than as a missing feature.
//!
//! Positions are in CHARACTERS, not bytes: the caret moves over what the user sees as one letter,
//! and a byte offset into a non-ASCII name would split it.

use super::Input;

const VK_BACK: u16 = 0x08;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_A: u16 = 0x41;
const VK_C: u16 = 0x43;
const VK_V: u16 = 0x56;
const VK_X: u16 = 0x58;
const VK_Y: u16 = 0x59;
const VK_Z: u16 = 0x5A;

/// How many steps Ctrl+Z can go back. A settings field holds a name or a path, not an essay.
const UNDO_DEPTH: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct LineEdit {
    pub text: String,
    /// Where the caret is, in characters from the start.
    pub caret: usize,
    /// The other end of the selection, when there is one. The selection is `anchor..caret` in
    /// whichever order those two come.
    pub anchor: Option<usize>,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// Whether the last change was typing, so a typed word undoes as one step rather than a
    /// letter at a time.
    typing: bool,
}

/// What a field needs to hear back after the keys have been applied.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// The text is different from what it was.
    pub changed: bool,
    /// The caret or the selection moved, so the field should be redrawn even if the text did not.
    pub moved: bool,
}

/// The clipboard, behind a seam so the rules can be tested without touching the real one.
pub trait Clipboard {
    fn get(&mut self) -> Option<String>;
    fn put(&mut self, text: &str);
}

/// The system clipboard.
pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn get(&mut self) -> Option<String> {
        crate::sys::clipboard::get()
    }
    fn put(&mut self, text: &str) {
        crate::sys::clipboard::put(text);
    }
}

impl LineEdit {
    /// A field just clicked into: the caret at the end, nothing selected.
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_string(),
            caret: text.chars().count(),
            ..Default::default()
        }
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// The selected range, low end first, or `None` when nothing is selected.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.caret {
            return None;
        }
        Some((anchor.min(self.caret), anchor.max(self.caret)))
    }

    pub fn selected_text(&self) -> Option<String> {
        let (low, high) = self.selection()?;
        Some(self.text.chars().skip(low).take(high - low).collect())
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.len();
        self.typing = false;
    }

    /// Put the caret at `at` — a click — dropping any selection.
    pub fn place(&mut self, at: usize) {
        self.caret = at.min(self.len());
        self.anchor = None;
        self.typing = false;
    }

    /// Move the caret to `at` and keep the other end where it was — a drag, or a Shift+click.
    pub fn drag_to(&mut self, at: usize) {
        if self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = at.min(self.len());
        self.typing = false;
    }

    /// Run one frame's keys and typed characters against the text.
    ///
    /// `accept` says which characters this field takes at all, and `max_chars` how long it may
    /// grow; a paste is held to both, the same as typing.
    pub fn apply(
        &mut self,
        input: &Input,
        accept: &dyn Fn(char) -> bool,
        max_chars: Option<usize>,
        clipboard: &mut dyn Clipboard,
    ) -> Applied {
        let before = (self.text.clone(), self.caret, self.anchor);

        // Typed characters first. `WM_CHAR` arrives after the key that made it, and a frame holds
        // at most a few of each; the Ctrl chords below never produce a printable character, so the
        // two cannot be confused.
        let typed: String = input
            .typed
            .chars()
            .filter(|c| !c.is_control() && accept(*c))
            .collect();
        if !typed.is_empty() {
            if !self.typing {
                self.snapshot();
            }
            self.insert(&typed, max_chars);
            self.typing = true;
        }

        for &vk in &input.keys {
            self.key(vk, input.ctrl, input.shift, accept, max_chars, clipboard);
        }

        Applied {
            changed: self.text != before.0,
            moved: self.caret != before.1 || self.anchor != before.2,
        }
    }

    fn key(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        accept: &dyn Fn(char) -> bool,
        max_chars: Option<usize>,
        clipboard: &mut dyn Clipboard,
    ) {
        match vk {
            VK_BACK => {
                if self.selection().is_some() {
                    self.edit(|s| s.delete_selection());
                } else if self.caret > 0 {
                    let from = if ctrl { self.word_back() } else { self.caret - 1 };
                    self.edit(|s| s.remove(from, s.caret));
                }
            }
            VK_DELETE if shift && !ctrl => {
                // Shift+Delete is the old cut, and Windows text boxes still honour it.
                self.cut(clipboard);
            }
            VK_DELETE => {
                if self.selection().is_some() {
                    self.edit(|s| s.delete_selection());
                } else if self.caret < self.len() {
                    let to = if ctrl { self.word_forward() } else { self.caret + 1 };
                    self.edit(|s| s.remove(s.caret, to));
                }
            }
            VK_LEFT | VK_RIGHT => {
                let forward = vk == VK_RIGHT;
                let target = match (self.selection(), shift, ctrl) {
                    // An arrow with a selection and no Shift collapses it to that side, which is
                    // what every Windows box does — the caret does not also step past it.
                    (Some((low, high)), false, false) => {
                        if forward { high } else { low }
                    }
                    _ if ctrl => {
                        if forward { self.word_forward() } else { self.word_back() }
                    }
                    _ if forward => (self.caret + 1).min(self.len()),
                    _ => self.caret.saturating_sub(1),
                };
                self.move_to(target, shift);
            }
            VK_HOME => self.move_to(0, shift),
            VK_END => self.move_to(self.len(), shift),
            VK_A if ctrl => self.select_all(),
            VK_C if ctrl => {
                if let Some(text) = self.selected_text() {
                    clipboard.put(&text);
                }
            }
            VK_INSERT if ctrl && !shift => {
                if let Some(text) = self.selected_text() {
                    clipboard.put(&text);
                }
            }
            VK_X if ctrl => self.cut(clipboard),
            VK_V if ctrl => self.paste(clipboard, accept, max_chars),
            VK_INSERT if shift && !ctrl => self.paste(clipboard, accept, max_chars),
            VK_Z if ctrl && shift => self.redo(),
            VK_Z if ctrl => self.undo(),
            VK_Y if ctrl => self.redo(),
            _ => {}
        }
    }

    fn cut(&mut self, clipboard: &mut dyn Clipboard) {
        if let Some(text) = self.selected_text() {
            clipboard.put(&text);
            self.edit(|s| s.delete_selection());
        }
    }

    fn paste(&mut self, clipboard: &mut dyn Clipboard, accept: &dyn Fn(char) -> bool, max_chars: Option<usize>) {
        let Some(pasted) = clipboard.get() else { return };
        // One line: a pasted line break becomes a space rather than ending the field's text
        // somewhere it cannot be seen, and anything else the field would not take is dropped.
        let clean: String = pasted
            .replace("\r\n", " ")
            .chars()
            .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
            .filter(|c| !c.is_control() && accept(*c))
            .collect();
        if clean.is_empty() {
            return;
        }
        self.edit(|s| s.insert(&clean, max_chars));
    }

    fn move_to(&mut self, target: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
        self.caret = target.min(self.len());
        self.typing = false;
    }

    /// A change that undoes as one step.
    fn edit(&mut self, change: impl FnOnce(&mut Self)) {
        self.snapshot();
        change(self);
        self.typing = false;
    }

    fn snapshot(&mut self) {
        self.undo.push((self.text.clone(), self.caret));
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn undo(&mut self) {
        if let Some((text, caret)) = self.undo.pop() {
            self.redo.push((std::mem::replace(&mut self.text, text), self.caret));
            self.caret = caret;
            self.anchor = None;
        }
        self.typing = false;
    }

    fn redo(&mut self) {
        if let Some((text, caret)) = self.redo.pop() {
            self.undo.push((std::mem::replace(&mut self.text, text), self.caret));
            self.caret = caret;
            self.anchor = None;
        }
        self.typing = false;
    }

    /// Put `text` at the caret, over the selection if there is one.
    fn insert(&mut self, text: &str, max_chars: Option<usize>) {
        self.delete_selection();
        let room = max_chars.map_or(usize::MAX, |max| max.saturating_sub(self.len()));
        let text: String = text.chars().take(room).collect();
        let at = byte_at(&self.text, self.caret);
        self.text.insert_str(at, &text);
        self.caret += text.chars().count();
    }

    fn delete_selection(&mut self) {
        if let Some((low, high)) = self.selection() {
            self.remove(low, high);
        }
        self.anchor = None;
    }

    /// Remove the characters `from..to` and leave the caret where they were.
    fn remove(&mut self, from: usize, to: usize) {
        let (from, to) = (from.min(to), from.max(to));
        let start = byte_at(&self.text, from);
        let end = byte_at(&self.text, to);
        self.text.replace_range(start..end, "");
        self.caret = from;
        self.anchor = None;
    }

    /// Where Ctrl+Left lands, and where Ctrl+Backspace deletes back to: over any spaces behind the
    /// caret, then to the start of the word before them.
    fn word_back(&self) -> usize {
        let glyphs: Vec<char> = self.text.chars().collect();
        let mut at = self.caret.min(glyphs.len());
        while at > 0 && class(glyphs[at - 1]) == Class::Space {
            at -= 1;
        }
        if at > 0 {
            let run = class(glyphs[at - 1]);
            while at > 0 && class(glyphs[at - 1]) == run {
                at -= 1;
            }
        }
        at
    }

    /// Where Ctrl+Right lands, and where Ctrl+Delete deletes up to: past the rest of this word and
    /// the spaces after it, to the start of the next one — the Windows text box's stop.
    fn word_forward(&self) -> usize {
        let glyphs: Vec<char> = self.text.chars().collect();
        let mut at = self.caret.min(glyphs.len());
        if at < glyphs.len() && class(glyphs[at]) != Class::Space {
            let run = class(glyphs[at]);
            while at < glyphs.len() && class(glyphs[at]) == run {
                at += 1;
            }
        }
        while at < glyphs.len() && class(glyphs[at]) == Class::Space {
            at += 1;
        }
        at
    }
}

/// Words stop where the KIND of character changes, so `C:\Users\me` is several stops and not one.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

pub fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map(|(at, _)| at)
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake(Option<String>);
    impl Clipboard for Fake {
        fn get(&mut self) -> Option<String> {
            self.0.clone()
        }
        fn put(&mut self, text: &str) {
            self.0 = Some(text.to_string());
        }
    }

    fn any(_: char) -> bool {
        true
    }

    fn keys(edit: &mut LineEdit, clip: &mut Fake, ctrl: bool, shift: bool, vks: &[u16]) -> Applied {
        let input = Input { keys: vks.to_vec(), ctrl, shift, ..Default::default() };
        edit.apply(&input, &any, None, clip)
    }

    fn typed(edit: &mut LineEdit, clip: &mut Fake, text: &str) -> Applied {
        let input = Input { typed: text.into(), ..Default::default() };
        edit.apply(&input, &any, None, clip)
    }

    #[test]
    fn ctrl_backspace_deletes_the_word_before_the_caret() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("icon size  ");
        assert!(keys(&mut edit, &mut clip, true, false, &[VK_BACK]).changed);
        assert_eq!(edit.text, "icon ");
        keys(&mut edit, &mut clip, true, false, &[VK_BACK]);
        assert_eq!(edit.text, "");
        // Nothing left: a no-op, not a panic.
        assert!(!keys(&mut edit, &mut clip, true, false, &[VK_BACK]).changed);
    }

    #[test]
    fn ctrl_backspace_stops_at_punctuation() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new(r"C:\Users\me");
        keys(&mut edit, &mut clip, true, false, &[VK_BACK]);
        assert_eq!(edit.text, r"C:\Users\");
    }

    #[test]
    fn ctrl_a_then_typing_replaces_everything() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("dock");
        keys(&mut edit, &mut clip, true, false, &[VK_A]);
        assert_eq!(edit.selection(), Some((0, 4)));
        typed(&mut edit, &mut clip, "s");
        assert_eq!(edit.text, "s");
        assert_eq!(edit.caret, 1);
    }

    #[test]
    fn ctrl_a_then_backspace_clears() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("sound volume");
        keys(&mut edit, &mut clip, true, false, &[VK_A, VK_BACK]);
        assert_eq!(edit.text, "");
    }

    #[test]
    fn arrows_move_and_shift_selects() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("abc def");
        keys(&mut edit, &mut clip, true, false, &[VK_LEFT]);
        assert_eq!(edit.caret, 4);
        keys(&mut edit, &mut clip, false, true, &[VK_LEFT, VK_LEFT]);
        assert_eq!(edit.selected_text().as_deref(), Some("c "));
        // Left with a selection lands on its low end rather than one further.
        keys(&mut edit, &mut clip, false, false, &[VK_LEFT]);
        assert_eq!((edit.caret, edit.selection()), (2, None));
        keys(&mut edit, &mut clip, false, true, &[VK_END]);
        assert_eq!(edit.selected_text().as_deref(), Some("c def"));
        keys(&mut edit, &mut clip, false, false, &[VK_HOME]);
        assert_eq!((edit.caret, edit.selection()), (0, None));
        keys(&mut edit, &mut clip, true, false, &[VK_RIGHT]);
        assert_eq!(edit.caret, 4);
    }

    #[test]
    fn delete_and_ctrl_delete_work_forward() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("one two three");
        keys(&mut edit, &mut clip, false, false, &[VK_HOME]);
        keys(&mut edit, &mut clip, true, false, &[VK_DELETE]);
        assert_eq!(edit.text, "two three");
        keys(&mut edit, &mut clip, false, false, &[VK_DELETE]);
        assert_eq!(edit.text, "wo three");
    }

    #[test]
    fn clipboard_round_trip() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("dock size");
        keys(&mut edit, &mut clip, true, false, &[VK_A, VK_C]);
        assert_eq!(clip.0.as_deref(), Some("dock size"));
        keys(&mut edit, &mut clip, true, false, &[VK_X]);
        assert_eq!(edit.text, "");
        clip.0 = Some("line one\r\nline two".into());
        keys(&mut edit, &mut clip, true, false, &[VK_V]);
        assert_eq!(edit.text, "line one line two");
    }

    #[test]
    fn undo_takes_back_a_typed_word_at_once_and_redo_restores_it() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("");
        typed(&mut edit, &mut clip, "do");
        typed(&mut edit, &mut clip, "ck");
        keys(&mut edit, &mut clip, true, false, &[VK_BACK]);
        assert_eq!(edit.text, "");
        keys(&mut edit, &mut clip, true, false, &[VK_Z]);
        assert_eq!(edit.text, "dock");
        keys(&mut edit, &mut clip, true, false, &[VK_Z]);
        assert_eq!(edit.text, "");
        keys(&mut edit, &mut clip, true, false, &[VK_Y]);
        assert_eq!(edit.text, "dock");
    }

    #[test]
    fn a_filter_and_a_length_hold_for_paste_as_for_typing() {
        let mut clip = Fake(Some("12a34".into()));
        let mut edit = LineEdit::new("");
        let input = Input { keys: vec![VK_V], ctrl: true, ..Default::default() };
        edit.apply(&input, &|c| c.is_ascii_digit(), Some(3), &mut clip);
        assert_eq!(edit.text, "123");
    }

    #[test]
    fn non_ascii_is_edited_by_character() {
        let mut clip = Fake::default();
        let mut edit = LineEdit::new("café ü");
        keys(&mut edit, &mut clip, false, false, &[VK_BACK]);
        assert_eq!(edit.text, "café ");
        keys(&mut edit, &mut clip, true, false, &[VK_BACK]);
        assert_eq!(edit.text, "");
    }
}
