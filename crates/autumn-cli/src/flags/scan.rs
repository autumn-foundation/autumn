//! Finds the places where an application's Rust source reads a feature flag.
//!
//! The scan walks raw tokens, not the parsed syntax tree, because most reads
//! sit inside `html! { @if flags.enabled("beta") { … } }`, where a syntax
//! tree holds one opaque macro call. Test code is left out: a flag that only
//! a test reads gates nothing in production.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use proc_macro2::{Delimiter, Group, Spacing, TokenStream, TokenTree};

/// A place in the source, as `path:line`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub file: String,
    pub line: usize,
}

impl std::fmt::Display for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

/// What the source says about feature flags.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// Files read.
    pub files: usize,
    /// Files that are not valid Rust tokens or could not be read.
    pub skipped: Vec<String>,
    /// Each flag key the code reads, with every place that reads it.
    pub reads: BTreeMap<String, Vec<Site>>,
    /// Keys with a declared default (`with_default("key", …)`).
    pub defaults: BTreeSet<String>,
    /// Reads whose key is worked out at run time.
    pub unresolved: Vec<Site>,
    /// The first place that names each string, read or not.
    pub literals: BTreeMap<String, Site>,
}

/// The key argument of a flag read, before constants are looked up.
enum Key {
    Literal(String),
    /// A path to a constant, by its last segment.
    Named(String),
    Computed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// A flag read. `sure` is false for a call that has the shape of a flag
    /// read, on something that does not look like a flag service.
    Read {
        sure: bool,
    },
    Default,
}

struct Found {
    key: Key,
    what: Use,
    site: Site,
}

/// String constants by name. A name with two different values, such as one
/// in each of two modules, stands for neither: `None`.
#[derive(Default)]
struct Constants(BTreeMap<String, Option<String>>);

impl Constants {
    fn add(&mut self, name: &str, value: Option<&str>) {
        self.0
            .entry(name.to_owned())
            .and_modify(|seen| {
                if seen.as_deref() != value {
                    *seen = None;
                }
            })
            .or_insert_with(|| value.map(str::to_owned));
    }
}

/// A module under `#[cfg(test)]`. The files it loads are test code too.
struct TestModule {
    /// Its path from the file's own module, such as `shop/tests`.
    path: PathBuf,
    /// `mod x { … }`: only the modules in it have files.
    inline: bool,
    /// The file that `#[path = "…"]` names.
    file: Option<String>,
}

#[derive(Default)]
struct FileScan {
    found: Vec<Found>,
    constants: Constants,
    literals: Vec<(String, Site)>,
    test_modules: Vec<TestModule>,
}

/// Scan every `.rs` file under each of `roots`, once.
#[must_use]
pub fn scan_roots(roots: &[PathBuf]) -> Scan {
    let mut files = Vec::new();
    for root in roots {
        crate::i18n::collect_rs_files(root, &mut files);
        files.retain(|path| !in_test_directory(root, path));
    }
    files.sort();
    // `.` and `src` name the same files in two ways.
    let mut seen = BTreeSet::new();
    files.retain(|path| seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())));

    let mut scan = Scan::default();
    let mut scanned = Vec::new();
    let mut test_files = Vec::new();
    for path in files {
        let name = path.strip_prefix(".").unwrap_or(&path);
        let name = name.to_string_lossy().replace('\\', "/");
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|source| scan_file(&source, &name));
        if let Some(file) = parsed {
            for module in &file.test_modules {
                test_files.extend(module_paths(&path, module));
            }
            scanned.push((path, file));
        } else {
            scan.skipped.push(name);
        }
    }
    // `#[path = "../x.rs"]` and a symlinked root need the real paths.
    let real = |path: &PathBuf| path.canonicalize().ok();
    let test_files: Vec<PathBuf> = test_files.iter().filter_map(real).collect();
    scanned.retain(|(path, _)| {
        let path = real(path).unwrap_or_else(|| path.clone());
        !test_files.iter().any(|test| path.starts_with(test))
    });
    resolve(scan, scanned.into_iter().map(|(_, file)| file).collect())
}

/// Whether `path` is in a package's `tests/` or `benches/` directory. A
/// module that is only called `tests` does not count.
fn in_test_directory(root: &Path, path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .any(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "tests" || name == "benches")
                && dir
                    .parent()
                    .is_some_and(|package| package.join("Cargo.toml").is_file())
        })
}

/// Where the code of `module`, declared in `file`, can live.
fn module_paths(file: &Path, module: &TestModule) -> Vec<PathBuf> {
    let parent = file.parent().unwrap_or_else(|| Path::new(""));
    let stem = file.file_stem().and_then(|stem| stem.to_str());
    let dir = match stem {
        Some("main" | "lib" | "mod") | None => parent.to_path_buf(),
        Some(stem) => parent.join(stem),
    };
    if let Some(named) = &module.file {
        // In an inline module the path starts at that module's directory,
        // else at the directory of `file`.
        return match module.path.parent() {
            Some(outer) if outer != Path::new("") => vec![dir.join(outer).join(named)],
            _ => vec![parent.join(named)],
        };
    }
    let mut paths = vec![dir.join(&module.path)];
    if !module.inline {
        paths.push(dir.join(module.path.with_extension("rs")));
    }
    paths
}

/// Look up constants and add up the files.
fn resolve(mut scan: Scan, files: Vec<FileScan>) -> Scan {
    let mut constants = Constants::default();
    for (name, value) in files.iter().flat_map(|file| &file.constants.0) {
        constants.add(name, value.as_deref());
    }
    scan.files = files.len();
    for file in files {
        for Found { key, what, site } in file.found {
            let key = match key {
                Key::Literal(key) => Some(key),
                Key::Named(name) => file
                    .constants
                    .0
                    .get(&name)
                    .or_else(|| constants.0.get(&name))
                    .cloned()
                    .flatten(),
                Key::Computed => None,
            };
            match (key, what) {
                (Some(key), Use::Read { .. }) => scan.reads.entry(key).or_default().push(site),
                (Some(key), Use::Default) => {
                    scan.defaults.insert(key);
                }
                (None, Use::Read { sure: true }) => scan.unresolved.push(site),
                (None, _) => {}
            }
        }
        for (literal, site) in file.literals {
            scan.literals.entry(literal).or_insert(site);
        }
    }
    scan
}

/// Scan one file, or `None` when it is not valid Rust tokens.
fn scan_file(source: &str, file: &str) -> Option<FileScan> {
    let stream = TokenStream::from_str(source).ok()?;
    let mut services = BTreeSet::new();
    find_services(&stream, &mut services);
    let mut walk = Walk {
        file,
        services,
        modules: PathBuf::new(),
        out: FileScan::default(),
    };
    walk.stream(stream);
    Some(walk.out)
}

/// Collect the names declared with a flag type: `flags: Flags`,
/// `service: &Arc<FeatureFlagService>`.
fn find_services(stream: &TokenStream, out: &mut BTreeSet<String>) {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    for (i, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Group(group) => find_services(&group.stream(), out),
            TokenTree::Ident(ident) if ident == "Flags" || ident == "FeatureFlagService" => {
                if let Some(name) = declared_name(&trees[..i]) {
                    out.insert(name);
                }
            }
            _ => {}
        }
    }
}

/// The `name` of a `name: some::Type<` that `before` ends with.
fn declared_name(before: &[TokenTree]) -> Option<String> {
    let mut i = before.len();
    while i > 0 {
        i -= 1;
        match &before[i] {
            TokenTree::Punct(p) if p.as_char() == ':' => {
                if i > 0 && is_path_separator(before, i + 1) {
                    i -= 1;
                } else {
                    return i.checked_sub(1).and_then(|at| ident_at(before, at));
                }
            }
            TokenTree::Punct(p) if matches!(p.as_char(), '&' | '<' | '\'') => {}
            TokenTree::Ident(_) => {}
            _ => return None,
        }
    }
    None
}

fn ident_at(trees: &[TokenTree], at: usize) -> Option<String> {
    match trees.get(at) {
        Some(TokenTree::Ident(ident)) => Some(ident.to_string()),
        _ => None,
    }
}

fn is_punct(tree: Option<&TokenTree>, wanted: char) -> bool {
    matches!(tree, Some(TokenTree::Punct(p)) if p.as_char() == wanted)
}

/// Whether the two tokens before `at` are `::`.
fn is_path_separator(trees: &[TokenTree], at: usize) -> bool {
    at >= 2
        && is_punct(trees.get(at - 1), ':')
        && matches!(&trees[at - 2], TokenTree::Punct(p) if p.as_char() == ':' && p.spacing() == Spacing::Joint)
}

/// The value of a string literal token.
fn string_value(tree: &TokenTree) -> Option<String> {
    let TokenTree::Literal(literal) = tree else {
        return None;
    };
    syn::parse_str::<syn::LitStr>(&literal.to_string())
        .ok()
        .map(|literal| literal.value())
}

/// The arguments of a call, split at its top-level commas.
fn arguments(group: &Group) -> Vec<Vec<TokenTree>> {
    let trees: Vec<TokenTree> = group.stream().into_iter().collect();
    let mut arguments: Vec<Vec<TokenTree>> = trees
        .split(|tree| is_punct(Some(tree), ','))
        .map(<[TokenTree]>::to_vec)
        .collect();
    if arguments.last().is_some_and(Vec::is_empty) {
        arguments.pop();
    }
    arguments
}

/// What the key argument `trees` says.
fn key_of(trees: &[TokenTree]) -> Key {
    let trees = match trees {
        [first, rest @ ..] if is_punct(Some(first), '&') => rest,
        _ => trees,
    };
    if let [only] = trees
        && let Some(value) = string_value(only)
    {
        return Key::Literal(value);
    }
    let is_path = trees
        .iter()
        .all(|tree| matches!(tree, TokenTree::Ident(_)) || is_punct(Some(tree), ':'));
    match trees.last() {
        Some(TokenTree::Ident(name)) if is_path => Key::Named(name.to_string()),
        _ => Key::Computed,
    }
}

/// What an attribute means for the item it is on.
#[derive(Default)]
struct Attribute {
    /// The item is compiled for tests only.
    test: bool,
    /// The key of `#[feature_flag("key")]`.
    flag: Option<String>,
    /// The file of `#[path = "file"]`.
    path: Option<String>,
}

fn read_attribute(stream: &TokenStream) -> Attribute {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    let arguments = trees.iter().find_map(|tree| match tree {
        TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => Some(group),
        _ => None,
    });
    let name = trees
        .iter()
        .take_while(|tree| matches!(tree, TokenTree::Ident(_)) || is_punct(Some(tree), ':'))
        .filter_map(|tree| match tree {
            TokenTree::Ident(ident) => Some(ident.to_string()),
            _ => None,
        })
        .last();
    let mut attribute = Attribute::default();
    match (name.as_deref(), arguments) {
        // `#[test]`, `#[tokio::test]`, `#[tokio::test(start_paused = true)]`.
        (Some("test"), _) => attribute.test = true,
        (Some("path"), None) => attribute.path = trees.last().and_then(string_value),
        (Some("cfg"), Some(condition)) => attribute.test = needs_test(&condition.stream()),
        (Some("feature_flag"), Some(arguments)) => {
            attribute.flag = arguments
                .stream()
                .into_iter()
                .next()
                .as_ref()
                .and_then(string_value);
        }
        // `#[cfg_attr(condition, feature_flag("key"))]`.
        (Some("cfg_attr"), Some(arguments)) => {
            attribute.flag = self::arguments(arguments)
                .into_iter()
                .skip(1)
                .find_map(|meta| read_attribute(&meta.into_iter().collect()).flag);
        }
        _ => {}
    }
    attribute
}

/// Whether a `cfg` condition holds in test builds only: `test`, or an
/// `all(…)` that has it. `any(test, …)` and `not(test)` do not.
fn needs_test(condition: &TokenStream) -> bool {
    let trees: Vec<TokenTree> = condition.clone().into_iter().collect();
    trees.iter().enumerate().any(|(i, tree)| match tree {
        TokenTree::Ident(ident) if ident == "test" => !is_punct(trees.get(i + 1), '='),
        TokenTree::Ident(ident) if ident == "all" => {
            matches!(trees.get(i + 1), Some(TokenTree::Group(group)) if needs_test(&group.stream()))
        }
        _ => false,
    })
}

struct Walk<'a> {
    file: &'a str,
    /// Names declared with a flag type in this file.
    services: BTreeSet<String>,
    /// The inline modules around the current token.
    modules: PathBuf,
    out: FileScan,
}

impl Walk<'_> {
    fn site(&self, tree: &TokenTree) -> Site {
        Site {
            file: self.file.to_owned(),
            line: tree.span().start().line,
        }
    }

    fn stream(&mut self, stream: TokenStream) {
        let trees: Vec<TokenTree> = stream.into_iter().collect();
        let mut i = 0;
        while i < trees.len() {
            if is_punct(trees.get(i), '#')
                && is_punct(trees.get(i + 1), '!')
                && let Some((attribute, next)) = attribute_at(&trees, i)
            {
                if attribute.test {
                    // `#![cfg(test)]` holds for the rest of the file or
                    // module, and for the files of the modules in it.
                    for item in trees.windows(3) {
                        self.note_test_module(item, None);
                    }
                    return;
                }
                i = next;
                continue;
            }
            // All attributes of an item count, in any order: `#[cfg(test)]`
            // can come after `#[feature_flag("key")]`.
            let mut test = false;
            let mut path = None;
            let mut flags = Vec::new();
            let start = i;
            while is_punct(trees.get(i), '#')
                && let Some((attribute, next)) = attribute_at(&trees, i)
            {
                test |= attribute.test;
                path = path.or(attribute.path);
                flags.extend(attribute.flag.map(|key| Found {
                    key: Key::Literal(key),
                    what: Use::Read { sure: true },
                    site: self.site(&trees[i]),
                }));
                i = next;
            }
            if test {
                i = self.skip_item(&trees, i, path);
                continue;
            }
            self.out.found.append(&mut flags);
            if i > start {
                continue;
            }
            self.token(&trees, i);
            if let TokenTree::Group(group) = &trees[i] {
                let module = module_name(&trees[..=i]);
                if let Some(name) = &module {
                    self.modules.push(name);
                }
                self.stream(group.stream());
                if module.is_some() {
                    self.modules.pop();
                }
            }
            i += 1;
        }
    }

    /// Record what the token at `i` starts: a call, a constant or a string.
    fn token(&mut self, trees: &[TokenTree], i: usize) {
        if let Some(value) = string_value(&trees[i]) {
            let site = self.site(&trees[i]);
            self.out.literals.push((value, site));
            return;
        }
        let TokenTree::Ident(ident) = &trees[i] else {
            return;
        };
        let name = ident.to_string();
        match (name.as_str(), trees.get(i + 1)) {
            ("const" | "static", Some(TokenTree::Ident(name))) => {
                let value = trees[i + 2..]
                    .iter()
                    .position(|tree| is_punct(Some(tree), '='))
                    .and_then(|equals| trees.get(i + 3 + equals..i + 5 + equals))
                    .filter(|value| is_punct(value.get(1), ';'))
                    .and_then(|value| string_value(&value[0]));
                if let Some(value) = value {
                    self.out.constants.add(&name.to_string(), Some(&value));
                }
            }
            ("enabled" | "is_enabled" | "with_default", Some(TokenTree::Group(group)))
                if group.delimiter() == Delimiter::Parenthesis =>
            {
                self.call(trees, i, &name, &arguments(group));
            }
            _ => {}
        }
    }

    /// Record a call to a method that takes a flag key.
    fn call(&mut self, trees: &[TokenTree], i: usize, method: &str, arguments: &[Vec<TokenTree>]) {
        let receiver = if is_punct(i.checked_sub(1).and_then(|at| trees.get(at)), '.') {
            i.checked_sub(2).and_then(|at| ident_at(trees, at))
        } else {
            None
        };
        // `Flags::enabled(&flags, "key")` has the receiver as its first
        // argument.
        let owner = is_path_separator(trees, i)
            .then(|| i.checked_sub(3).and_then(|at| ident_at(trees, at)))
            .flatten()
            .filter(|owner| owner == "Flags" || owner == "FeatureFlagService");
        let is_method = is_punct(i.checked_sub(1).and_then(|at| trees.get(at)), '.');
        if !is_method && owner.is_none() {
            return;
        }
        let arguments = &arguments[usize::from(owner.is_some()).min(arguments.len())..];
        let expected = if method == "enabled" { 1 } else { 2 };
        if arguments.len() != expected {
            return;
        }
        let what = if method == "with_default" {
            Use::Default
        } else {
            let named_flags = receiver.is_some_and(|name| {
                self.services.contains(&name) || name.to_ascii_lowercase().contains("flag")
            });
            Use::Read {
                // Nothing else in Autumn has a two-argument `is_enabled`.
                sure: owner.is_some() || named_flags || method == "is_enabled",
            }
        };
        self.out.found.push(Found {
            key: key_of(&arguments[0]),
            what,
            site: self.site(&trees[i]),
        });
    }

    /// The index after the item that starts at `i`. A module is noted,
    /// because its files are test code too.
    fn skip_item(&mut self, trees: &[TokenTree], mut i: usize, path: Option<String>) -> usize {
        let start = i;
        let mut angles = 0_usize;
        while let Some(tree) = trees.get(i) {
            i += 1;
            match tree {
                TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                    self.note_test_module(&trees[start..i], path);
                    break;
                }
                TokenTree::Punct(p) => match p.as_char() {
                    ';' => {
                        self.note_test_module(&trees[start..i], path);
                        break;
                    }
                    '<' => angles += 1,
                    // Not the arrow of `->` or `=>`.
                    '>' if !is_punct(trees.get(i - 2), '-') && !is_punct(trees.get(i - 2), '=') => {
                        angles = angles.saturating_sub(1);
                    }
                    // A match arm, a field or a parameter ends here.
                    ',' if angles == 0 => break,
                    _ => {}
                },
                _ => {}
            }
        }
        i
    }

    fn note_test_module(&mut self, item: &[TokenTree], file: Option<String>) {
        if let Some(name) = module_name(item) {
            self.out.test_modules.push(TestModule {
                path: self.modules.join(name),
                inline: !is_punct(item.last(), ';'),
                file,
            });
        }
    }
}

/// The name of the module, when `item` ends with `mod name;` or
/// `mod name { … }`.
fn module_name(item: &[TokenTree]) -> Option<String> {
    let [.., TokenTree::Ident(keyword), TokenTree::Ident(name), end] = item else {
        return None;
    };
    let is_body = matches!(end, TokenTree::Group(body) if body.delimiter() == Delimiter::Brace);
    (keyword == "mod" && (is_body || is_punct(Some(end), ';'))).then(|| name.to_string())
}

/// The attribute at `i` (`#[…]` or `#![…]`) and the index after it.
fn attribute_at(trees: &[TokenTree], i: usize) -> Option<(Attribute, usize)> {
    let at = i + 1 + usize::from(is_punct(trees.get(i + 1), '!'));
    match trees.get(at) {
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Bracket => {
            Some((read_attribute(&group.stream()), at + 1))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
