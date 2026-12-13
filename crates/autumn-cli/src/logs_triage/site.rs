//! Panic sites: where a backtrace says a panic happened.
//!
//! Autumn's panic event carries a `backtrace` field when `RUST_BACKTRACE` is
//! set. Two panics share nearly all of their frames (the reporting hook, the
//! panic machinery, tokio, hyper, axum, Autumn's middleware), so the frames
//! are kept out of the template's words, where they would make every panic
//! look like every other (#3968). What the frames do tell apart is the first
//! one past the panic machinery: the code that panicked. That frame is the
//! event's site, and two panics at different sites are different families.

/// Crates whose frames are never a panic site: the standard library and the
/// error crates whose capture code opens a backtrace.
const MACHINERY_CRATES: &[&str] = &["std", "core", "alloc", "backtrace", "anyhow", "eyre"];

/// `true` for a field that holds a backtrace (`backtrace`,
/// `error.backtrace`, `panic_backtrace`).
pub(super) fn is_backtrace_key(key: &str) -> bool {
    key == "backtrace" || key.ends_with(".backtrace") || key.ends_with("_backtrace")
}

/// The first frame of `backtrace` past the panic machinery that is not the
/// standard library's: the function that panicked, without its symbol hash.
///
/// A backtrace is the text of `std::backtrace::Backtrace`, one `N: symbol`
/// line per frame (other lines, such as `at file:line`, are skipped). When
/// the backtrace holds a `std::panicking` or `core::panicking` frame, the
/// search starts there, so the hook that captured it is never the site.
/// `None` when no frame qualifies: no backtrace was captured, or it was cut
/// before the app's frames.
#[must_use]
pub fn panic_site(backtrace: &str) -> Option<String> {
    let frames: Vec<&str> = backtrace.lines().filter_map(frame_symbol).collect();
    let start = frames
        .iter()
        .position(|frame| is_panic_frame(frame))
        .unwrap_or(0);
    frames[start..]
        .iter()
        .find(|frame| frame_crate(frame).is_some_and(|name| !is_machinery(name)))
        .map(|frame| strip_hash(frame).to_owned())
}

/// The symbol of a `   N: symbol` line.
fn frame_symbol(line: &str) -> Option<&str> {
    let (index, symbol) = line.trim_start().split_once(": ")?;
    (!index.is_empty() && index.bytes().all(|b| b.is_ascii_digit())).then(|| symbol.trim())
}

fn is_panic_frame(symbol: &str) -> bool {
    symbol.starts_with("std::panicking::")
        || symbol.starts_with("core::panicking::")
        || symbol.ends_with("rust_begin_unwind")
}

fn is_machinery(name: &str) -> bool {
    name.starts_with("__") || MACHINERY_CRATES.contains(&name)
}

/// The crate a frame's code belongs to: the first path segment, or for an
/// impl (`<T as Trait>::f`) the crate of `T`, else of the trait when `T` is
/// not a path (`<usize as core::ops::Index>::index`). `None` for a symbol
/// that is not a Rust path (`main`, `_start`).
fn frame_crate(symbol: &str) -> Option<&str> {
    let Some(inner) = symbol.strip_prefix('<') else {
        return path_crate(symbol);
    };
    path_crate(inner).or_else(|| {
        let (_, trait_path) = inner.split_once(" as ")?;
        path_crate(trait_path)
    })
}

/// The first segment of `path` when it is an identifier followed by `::`.
fn path_crate(path: &str) -> Option<&str> {
    let (first, _) = path.split_once("::")?;
    let is_ident = !first.is_empty()
        && first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    is_ident.then_some(first)
}

/// `symbol` without a trailing `::h<16 hex digits>` hash.
fn strip_hash(symbol: &str) -> &str {
    match symbol.rsplit_once("::") {
        Some((head, hash))
            if hash.len() == 17
                && hash.starts_with('h')
                && hash[1..].bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            head
        }
        _ => symbol,
    }
}

/// `text` without its `backtrace="…"` (compact and full formats) or
/// `backtrace: "…"` (pretty format) field, and the panic site of that field.
///
/// tracing writes a string field with its `Debug` escapes, so the whole
/// backtrace is one quoted value on the event's line.
pub(super) fn cut_backtrace(text: &str) -> (String, Option<String>) {
    for marker in ["backtrace=\"", "backtrace: \""] {
        let mut from = 0;
        while let Some(found) = text[from..].find(marker) {
            let at = from + found;
            from = at + marker.len();
            if at > 0 && !text[..at].ends_with(|c: char| c.is_whitespace()) {
                continue;
            }
            let Some(len) = quoted_len(&text[from..]) else {
                continue;
            };
            let value = unescape(&text[from..from + len]);
            let before = text[..at].trim_end().trim_end_matches(',');
            let after = text[from + len + 1..].trim_start_matches(',').trim_start();
            let mut kept = before.to_owned();
            if !kept.is_empty() && !after.is_empty() {
                kept.push_str(if marker.ends_with(": \"") { ", " } else { " " });
            }
            kept.push_str(after);
            return (kept, panic_site(&value));
        }
    }
    (text.to_owned(), None)
}

/// The length of a quoted value up to its closing `"`, skipping `\` escapes.
fn quoted_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(&b) = bytes.get(at) {
        match b {
            b'\\' => at += 2,
            b'"' => return Some(at),
            _ => at += 1,
        }
    }
    None
}

/// The `Debug` escapes of a string undone: `\n`, `\t`, `\"`, `\\`.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}
