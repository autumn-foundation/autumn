//! One line of text under a caret: what a key press does to it.
//!
//! It knows no window, so the tests type into it directly. Offsets are byte
//! offsets on `char` boundaries. The platform's input methods count UTF-16
//! units, so the conversions are here too.

use std::ops::Range;

use autumn_view::MAX_INPUT_LEN;
use unicode_segmentation::UnicodeSegmentation;

/// The text, the selection, and the part an input method is composing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Line {
    text: String,
    /// Where the selection starts, and where the caret is. The caret can be
    /// before the start.
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
}

/// Which way a key moves the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    /// One character back.
    Left,
    /// One character on.
    Right,
    /// To the start.
    Home,
    /// To the end.
    End,
}

impl Line {
    /// A line that holds `text`, with the caret at its end. Line breaks are
    /// dropped, as a browser drops them from a one-line input.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let text = one_line(text);
        let end = text.len();
        Self {
            text,
            anchor: end,
            caret: end,
            marked: None,
        }
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret's offset.
    #[must_use]
    pub const fn caret(&self) -> usize {
        self.caret
    }

    /// The selected range, empty when nothing is selected.
    #[must_use]
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    /// Whether the caret is at the start of the selection.
    #[must_use]
    pub const fn reversed(&self) -> bool {
        self.caret < self.anchor
    }

    /// The selected text.
    #[must_use]
    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// The range an input method is composing.
    #[must_use]
    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// Accept what an input method composed.
    pub const fn unmark(&mut self) {
        self.marked = None;
    }

    /// Move the caret. With `select`, the selection grows or shrinks;
    /// without it, a selection collapses to the side the key points at.
    pub fn go(&mut self, to: Move, select: bool) {
        let selection = self.selection();
        let target = match to {
            Move::Left if !select && !selection.is_empty() => selection.start,
            Move::Right if !select && !selection.is_empty() => selection.end,
            Move::Left => self.before(self.caret),
            Move::Right => self.after(self.caret),
            Move::Home => 0,
            Move::End => self.text.len(),
        };
        self.place(target, select);
    }

    /// Put the caret at `offset`, or at the nearest boundary before it.
    pub fn place(&mut self, offset: usize, select: bool) {
        self.caret = self.floor(offset);
        if !select {
            self.anchor = self.caret;
        }
    }

    /// Select everything.
    pub const fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// Delete the selection, or the character before the caret.
    pub fn backspace(&mut self) {
        if self.selection().is_empty() {
            self.place(self.before(self.caret), true);
        }
        self.insert(None, "");
    }

    /// Delete the selection, or the character after the caret.
    pub fn delete(&mut self) {
        if self.selection().is_empty() {
            self.place(self.after(self.caret), true);
        }
        self.insert(None, "");
    }

    /// Put `new` in place of `range`, or of the composed text, or of the
    /// selection. The caret goes after it. Line breaks are dropped, and so is
    /// what goes past [`MAX_INPUT_LEN`]. Returns the range `new` takes.
    pub fn insert(&mut self, range: Option<Range<usize>>, new: &str) -> Range<usize> {
        let range = range
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection());
        let range = self.floor(range.start)..self.floor(range.end.max(range.start));
        let kept = utf16_len(&self.text) - utf16_len(&self.text[range.clone()]);
        let mut room = MAX_INPUT_LEN.saturating_sub(kept);
        let new: String = one_line(new)
            .chars()
            .take_while(|c| {
                let fits = c.len_utf16() <= room;
                room = room.saturating_sub(c.len_utf16());
                fits
            })
            .collect();
        self.text.replace_range(range.clone(), &new);
        self.marked = None;
        let end = range.start + new.len();
        self.anchor = end;
        self.caret = end;
        range.start..end
    }

    /// [`Self::insert`], with `new` still being composed. `selected` is a
    /// UTF-16 range inside `new`.
    pub fn compose(
        &mut self,
        range: Option<Range<usize>>,
        new: &str,
        selected: Option<Range<usize>>,
    ) {
        let placed = self.insert(range, new);
        if let Some(selected) = selected {
            let composed = &self.text[placed.clone()];
            let start = placed.start + from_utf16(composed, selected.start);
            let end = placed.start + from_utf16(composed, selected.end);
            self.anchor = start;
            self.caret = end;
        }
        self.marked = (!placed.is_empty()).then_some(placed);
    }

    /// A UTF-16 range as byte offsets.
    #[must_use]
    pub fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        from_utf16(&self.text, range.start)..from_utf16(&self.text, range.end)
    }

    /// A byte range as UTF-16 offsets.
    #[must_use]
    pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }

    /// A byte offset as a UTF-16 offset.
    #[must_use]
    pub fn to_utf16(&self, offset: usize) -> usize {
        utf16_len(&self.text[..self.floor(offset)])
    }

    /// The start of the character before `offset`, as a reader counts
    /// characters.
    fn before(&self, offset: usize) -> usize {
        self.text[..offset]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(at, _)| at)
    }

    /// The end of the character after `offset`.
    fn after(&self, offset: usize) -> usize {
        self.text[offset..]
            .graphemes(true)
            .next()
            .map_or(offset, |character| offset + character.len())
    }

    fn floor(&self, offset: usize) -> usize {
        self.text.floor_char_boundary(offset)
    }
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], "")
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The byte offset of the UTF-16 offset `units` in `text`, or its end.
fn from_utf16(text: &str, units: usize) -> usize {
    let mut seen = 0;
    text.char_indices()
        .find(|(_, c)| {
            let here = seen >= units;
            seen += c.len_utf16();
            here
        })
        .map_or(text.len(), |(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_goes_in_at_the_caret_and_replaces_a_selection() {
        let mut line = Line::new("ac");
        line.go(Move::Left, false);
        line.insert(None, "b");
        assert_eq!((line.text(), line.caret()), ("abc", 2));
        line.select_all();
        assert_eq!(line.selected(), "abc");
        line.insert(None, "x");
        assert_eq!((line.text(), line.selection()), ("x", 1..1));
    }

    #[test]
    fn keys_move_and_delete_whole_characters() {
        // A flag is two scalars, and "é" here is a letter and an accent.
        let mut line = Line::new("a🇫🇷e\u{301}");
        line.backspace();
        assert_eq!(line.text(), "a🇫🇷");
        line.go(Move::Left, false);
        assert_eq!(line.caret(), 1);
        line.delete();
        assert_eq!(line.text(), "a");
        line.delete();
        assert_eq!(line.text(), "a", "nothing is after the caret");
        line.go(Move::Home, false);
        line.backspace();
        assert_eq!(line.text(), "a", "nothing is before the caret");
    }

    #[test]
    fn a_selection_grows_back_and_collapses_to_the_side_of_the_key() {
        let mut line = Line::new("abcd");
        line.go(Move::Left, true);
        line.go(Move::Left, true);
        assert_eq!((line.selected(), line.reversed()), ("cd", true));
        let mut right = line.clone();
        line.go(Move::Left, false);
        assert_eq!(line.selection(), 2..2);
        right.go(Move::Right, false);
        assert_eq!(right.selection(), 4..4);
        right.go(Move::Home, true);
        right.backspace();
        assert_eq!(right.text(), "");
    }

    #[test]
    fn line_breaks_and_text_past_the_limit_are_dropped() {
        assert_eq!(Line::new("a\r\nb").text(), "ab");
        let mut line = Line::new(&"x".repeat(MAX_INPUT_LEN - 1));
        // Two units do not fit in one.
        line.insert(None, "🙂");
        assert_eq!(utf16_len(line.text()), MAX_INPUT_LEN - 1);
        line.insert(None, "\nyz");
        assert_eq!(utf16_len(line.text()), MAX_INPUT_LEN);
        assert!(line.text().ends_with("xy"));
        // A selection makes room for what replaces it.
        line.select_all();
        line.insert(None, "short");
        assert_eq!(line.text(), "short");
    }

    #[test]
    fn a_server_value_over_the_limit_stays_and_only_shrinks() {
        let mut line = Line::new(&"x".repeat(MAX_INPUT_LEN + 2));
        line.insert(None, "y");
        assert_eq!(line.text().len(), MAX_INPUT_LEN + 2);
        line.backspace();
        assert_eq!(line.text().len(), MAX_INPUT_LEN + 1);
    }

    #[test]
    fn composed_text_is_replaced_until_it_is_accepted() {
        let mut line = Line::new("A🙂Z");
        let range = line.range_from_utf16(&(1..3));
        assert_eq!(range, 1..5);
        line.compose(Some(range), "é🙂", Some(1..3));
        assert_eq!(line.text(), "Aé🙂Z");
        assert_eq!((line.marked(), line.selection()), (Some(1..7), 3..7));
        line.compose(None, "漢", Some(1..1));
        assert_eq!((line.text(), line.marked()), ("A漢Z", Some(1..4)));
        line.insert(None, "字");
        assert_eq!((line.text(), line.marked()), ("A字Z", None));
        assert_eq!(line.range_to_utf16(&(1..4)), 1..2);
    }

    #[test]
    fn offsets_past_the_end_or_inside_a_character_are_safe() {
        let mut line = Line::new("é");
        line.place(1, false);
        assert_eq!(line.caret(), 0);
        line.place(99, false);
        assert_eq!(line.caret(), 2);
        assert_eq!(line.range_from_utf16(&(5..9)), 2..2);
        line.insert(Some(Range { start: 7, end: 3 }), "x");
        assert_eq!(line.text(), "éx");
    }
}
