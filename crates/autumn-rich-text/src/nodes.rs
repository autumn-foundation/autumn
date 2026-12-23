//! Node counts for a bounded render: what the Markdown parser and the HTML
//! sanitizer each keep in memory.
//!
//! Both build a tree. The parser keeps up to 144 bytes for each node (48
//! bytes, times 3 while its `Vec` doubles), and the sanitizer about 200. A
//! node can come from one byte of source, so a byte limit does not bound
//! either tree. A node limit does.

/// The most cells that pulldown-cmark adds to short table rows in one
/// document.
const MAX_AUTOCOMPLETED_CELLS: usize = 1 << 18;

/// An upper estimate of the nodes the parser makes for `source`.
///
/// One pass, no allocation. The parser starts a node only at a byte that has
/// a meaning in Markdown, and each such byte makes at most two: the item and
/// the text before it. Each table row also makes a row, a cell, and the cells
/// it leaves out. Prose without markup counts about two nodes for each line.
pub fn parser_nodes(source: &str) -> usize {
    let mut nodes = 2usize;
    let mut padding = 0usize;
    // Columns of the table that the current lines can belong to. Zero outside
    // a table.
    let mut columns = 0usize;
    for line in lines(source) {
        let bytes = line.as_bytes();
        let markup = (0..bytes.len()).filter(|&at| is_markup(bytes, at)).count();
        // The line end is one more markup byte.
        nodes = nodes.saturating_add(markup.saturating_add(1).saturating_mul(2));

        let pipes = line.matches('|').count();
        if bytes.iter().all(|byte| matches!(byte, b' ' | b'\t')) {
            columns = 0;
            continue;
        }
        if is_delimiter_row(bytes) {
            columns = columns.max(pipes.saturating_add(1));
        }
        // A row that looks like a delimiter row can also be a body row.
        if columns > 0 {
            nodes = nodes.saturating_add(2);
            padding = padding.saturating_add(columns.saturating_sub(pipes));
        }
    }
    nodes.saturating_add(padding.min(MAX_AUTOCOMPLETED_CELLS))
}

/// The lines of `source`. A line ends at `\n`, `\r\n` or `\r`, and `\r\n` is
/// one end: an empty line between them would end a table.
fn lines(source: &str) -> impl Iterator<Item = &str> {
    source
        .split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
}

/// Whether the byte at `at` can start a parser node.
fn is_markup(line: &[u8], at: usize) -> bool {
    let Some(byte) = line.get(at) else {
        return false;
    };
    match byte {
        b'*' | b'_' | b'&' | b'\\' | b'[' | b']' | b'<' | b'>' | b'!' | b'`' | b'|' | b'~'
        | b'#' | b'\t' => true,
        // A list marker needs white space, or the line end, after it.
        b'-' | b'+' => ends_marker(line, at),
        b'.' | b')' => {
            ends_marker(line, at)
                && at
                    .checked_sub(1)
                    .and_then(|before| line.get(before))
                    .is_some_and(u8::is_ascii_digit)
        }
        _ => false,
    }
}

fn ends_marker(line: &[u8], at: usize) -> bool {
    line.get(at.saturating_add(1))
        .is_none_or(|&byte| is_space(byte))
}

/// White space as the parser reads it inside a line: vertical tab too.
const fn is_space(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == b'\x0b'
}

/// Whether a line can be the row under a table's header. `>` is a block quote
/// that holds the table.
fn is_delimiter_row(line: &[u8]) -> bool {
    line.contains(&b'-')
        && line
            .iter()
            .all(|byte| matches!(byte, b'|' | b'-' | b':' | b'>') || is_space(*byte))
}

/// Counts the nodes the sanitizer will make for HTML, as the HTML is written.
///
/// An element is a `<` that does not start an end tag. A text node is a run
/// of text before a `<`. The writer escapes `<` in text and attributes, so
/// each `<` is a tag. A NUL counts as a node, because the sanitizer spends
/// about half a node on each one.
#[derive(Debug, Default)]
pub struct DomNodes {
    count: usize,
    last: Option<u8>,
}

impl DomNodes {
    /// Count the nodes in `html`, the next part of the same document.
    pub fn read(&mut self, html: &str) {
        for &byte in html.as_bytes() {
            let new = match (self.last, byte) {
                // The `<` before was counted as an element.
                (Some(b'<'), b'/') => {
                    self.count = self.count.saturating_sub(1);
                    0
                }
                (None | Some(b'>'), b'<') | (_, 0) => 1,
                (_, b'<') => 2,
                _ => 0,
            };
            self.count = self.count.saturating_add(new);
            self.last = Some(byte);
        }
    }

    /// The nodes so far.
    pub const fn count(&self) -> usize {
        self.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dom(parts: &[&str]) -> usize {
        let mut nodes = DomNodes::default();
        for part in parts {
            nodes.read(part);
        }
        nodes.count()
    }

    #[test]
    fn dom_nodes_are_elements_and_text_runs() {
        assert_eq!(dom(&["<p>a</p>\n"]), 2);
        assert_eq!(dom(&["<p>a <em>b</em> c</p>"]), 5);
        assert_eq!(dom(&["<hr />\n<hr />"]), 3);
        assert_eq!(dom(&["a\0b\0"]), 2);
    }

    #[test]
    fn dom_nodes_do_not_depend_on_where_a_write_splits() {
        assert_eq!(dom(&["<", "p>a<", "/p", ">"]), dom(&["<p>a</p>"]));
    }

    #[test]
    fn prose_counts_two_nodes_for_each_line() {
        let line = "It's plain prose, with well-known marks: 3.5 (or so); \"quoted\".\n";
        assert_eq!(parser_nodes(&line.repeat(100)), 2 + 2 * 101);
    }

    #[test]
    fn short_table_rows_count_the_cells_they_leave_out() {
        for end in ["\n", "\r\n", "\r"] {
            let table = format!(
                "{}{end}{}{end}{}",
                "|a".repeat(100),
                "|-".repeat(100),
                format!("a{end}").repeat(50)
            );
            assert!(parser_nodes(&table) >= 50 * 100, "{end:?}");
            let dashes = table.replace(&format!("a{end}a"), &format!("-{end}-"));
            assert!(parser_nodes(&dashes) >= 50 * 100, "{end:?}");
        }
        // A form feed is not a blank line, so the table goes on.
        let feeds = format!(
            "{}\n{}\n{}",
            "|a".repeat(100),
            "|-".repeat(100),
            "\x0c\na\n".repeat(50)
        );
        assert!(parser_nodes(&feeds) >= 50 * 100);
        // The rows after a blank line are prose.
        let prose = format!("|a|b|\n|-|-|\n\n{}", "a\n".repeat(50));
        assert!(parser_nodes(&prose) < 150, "{}", parser_nodes(&prose));
    }

    #[test]
    fn every_parser_node_seen_as_an_event_is_in_the_estimate() {
        use pulldown_cmark::{Event, Options, Parser};
        let units = [
            "*a* ",
            "a\n",
            "a\n\n",
            "- a\n",
            "- - ",
            "- \n",
            "1. a\n",
            "1) ",
            "> ",
            ">\ta\n",
            "    a\n",
            "#\n",
            "***\n",
            "`a` ",
            "[a](b)",
            "<a>",
            "a  \n",
            "a\\\n",
            "&amp;",
            "|a|\n|-|\na\na\n\n",
            "> |a|b|\n> |-|-|\n> a\n\n",
            "- |a|b|\n  |-|-|\n  a\n\n",
            "a|b\n-|-\na\n\n",
            "a\r\n",
            "a\r",
        ];
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        for unit in units {
            for repeat in [1, 2, 50] {
                let source = unit.repeat(repeat);
                // An end event is not a node of its own.
                let nodes = Parser::new_ext(&source, options)
                    .filter(|event| !matches!(event, Event::End(_)))
                    .count();
                assert!(nodes <= parser_nodes(&source), "{unit:?} × {repeat}");
            }
        }
    }
}
