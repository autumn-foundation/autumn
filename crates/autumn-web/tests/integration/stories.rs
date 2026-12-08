//! CI anti-rot harness for the widget story gallery (issue #1526).
//!
//! Renders every built-in story (no panic, non-empty, balanced HTML, unique
//! slugs), enforces the story coverage gate against `src/widgets/`, and
//! pins the `story!` macro's source-fidelity and zero-arg purity contracts.
//!
//! Run with `cargo test -p autumn-web --test integration_tests stories`.

#![cfg(feature = "maud")]

use autumn_web::config::{AutumnConfig, MockEnv};
use autumn_web::stories::{self, Story, StoryGallery, StoryRegistry, story};

// ── Strict balanced-HTML checker ─────────────────────────────────────────
//
// `autumn_web`'s internal `test_html` parser is crate-private (and lenient:
// it auto-closes). This local checker is strict: every non-void open tag must
// be closed by a matching close tag, in order.

/// Elements that never take a closing tag.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Elements whose content is raw text (no nested tags are parsed).
const RAW_TEXT_ELEMENTS: &[&str] = &["script", "style", "textarea", "title"];

/// Panics with a descriptive message when `html` is not well-formed
/// (mismatched, unclosed, or stray-closed tags).
fn assert_balanced_html(html: &str, context: &str) {
    let bytes = html.as_bytes();
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..]
                .find("-->")
                .unwrap_or_else(|| panic!("unterminated comment in {context}:\n{html}"));
            i += 4 + end + 3;
            continue;
        }
        if html[i..].starts_with("<!") {
            // Doctype or other declaration.
            let end = html[i..]
                .find('>')
                .unwrap_or_else(|| panic!("unterminated declaration in {context}:\n{html}"));
            i += end + 1;
            continue;
        }

        let closing = html[i..].starts_with("</");
        let name_start = i + if closing { 2 } else { 1 };
        let name_len = html[name_start..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(html.len() - name_start);
        let name = html[name_start..name_start + name_len].to_ascii_lowercase();
        assert!(
            !name.is_empty(),
            "malformed tag at byte {i} in {context}:\n{html}"
        );

        // Find the true end of the tag, skipping `>` inside quoted attributes.
        let mut j = name_start + name_len;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            match (quote, bytes[j]) {
                (Some(q), c) if c == q => quote = None,
                (None, b'"') => quote = Some(b'"'),
                (None, b'\'') => quote = Some(b'\''),
                (None, b'>') => break,
                _ => {}
            }
            j += 1;
        }
        assert!(
            j < bytes.len(),
            "unterminated tag <{name} in {context}:\n{html}"
        );
        let self_closing = j > 0 && bytes[j - 1] == b'/';

        if closing {
            let open = stack.pop().unwrap_or_else(|| {
                panic!("closing </{name}> with no open tag in {context}:\n{html}")
            });
            assert_eq!(
                open, name,
                "mismatched close tag in {context}: expected </{open}>, found </{name}>:\n{html}"
            );
            i = j + 1;
            continue;
        }

        if !self_closing && !VOID_ELEMENTS.contains(&name.as_str()) {
            if RAW_TEXT_ELEMENTS.contains(&name.as_str()) {
                // Skip raw content up to the matching close tag.
                let close = format!("</{name}");
                let rest_start = j + 1;
                let end = html[rest_start..]
                    .to_ascii_lowercase()
                    .find(&close)
                    .unwrap_or_else(|| {
                        panic!("unclosed raw-text element <{name}> in {context}:\n{html}")
                    });
                let close_gt = html[rest_start + end..]
                    .find('>')
                    .unwrap_or_else(|| panic!("unterminated </{name}> in {context}:\n{html}"));
                i = rest_start + end + close_gt + 1;
                continue;
            }
            stack.push(name);
        }
        i = j + 1;
    }

    assert!(
        stack.is_empty(),
        "unclosed tags {stack:?} in {context}:\n{html}"
    );
}

#[test]
fn balanced_html_checker_rejects_malformed_markup() {
    // Sanity-check the harness itself so a broken checker can't green-light
    // rotten widget markup.
    assert_balanced_html(
        r#"<div class="a > b"><p>ok<br></p></div><input value="x">"#,
        "self-test",
    );
    for bad in ["<div><p></div>", "<div>", "</div>", "<span><b></span></b>"] {
        let result = std::panic::catch_unwind(|| assert_balanced_html(bad, "self-test"));
        assert!(result.is_err(), "checker should reject {bad}");
    }
}

// ── T7 (AC3/AC8): every builtin story renders, panic-free and non-empty ──

#[test]
fn every_builtin_story_renders_without_panic_and_nonempty() {
    let registry = stories::builtin();
    assert!(
        !registry.stories().is_empty(),
        "stories::builtin() must ship at least one story per gallery-visible widget"
    );
    for story in registry.stories() {
        let markup = story.render().unwrap_or_else(|err| {
            panic!("builtin story `{}` failed to render: {err}", story.slug())
        });
        assert!(
            !markup.into_string().trim().is_empty(),
            "builtin story `{}` rendered empty markup",
            story.slug()
        );
    }
}

// ── T8 (AC8, R9): rendered builtin HTML is well-formed/balanced ──────────

#[test]
fn every_builtin_story_renders_balanced_html() {
    for story in stories::builtin().stories() {
        let html = story
            .render()
            .unwrap_or_else(|err| panic!("builtin story `{}` failed: {err}", story.slug()))
            .into_string();
        assert_balanced_html(&html, &format!("builtin story `{}`", story.slug()));
    }
}

// ── T9 (AC8): slugs unique + well-formed, groups/names non-empty ─────────

fn is_well_formed_slug(slug: &str) -> bool {
    // ^[a-z0-9]+(-[a-z0-9]+)*$ without pulling in a regex dependency.
    !slug.is_empty()
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[test]
fn builtin_slugs_unique_groups_and_names_nonempty() {
    let registry = stories::builtin();
    let mut seen = std::collections::HashSet::new();
    for story in registry.stories() {
        assert!(
            !story.group().trim().is_empty(),
            "story `{}` has an empty group",
            story.slug()
        );
        assert!(
            !story.name().trim().is_empty(),
            "story `{}` has an empty name",
            story.slug()
        );
        assert!(
            is_well_formed_slug(story.slug()),
            "slug `{}` must match ^[a-z0-9]+(-[a-z0-9]+)*$",
            story.slug()
        );
        assert!(
            seen.insert(story.slug().to_owned()),
            "duplicate builtin slug `{}`",
            story.slug()
        );
    }
}

// ── T10 (AC9): coverage gate part 1 — inventory diffed both directions ───

/// Expected slugs: one story per gallery-visible widget in
/// `crates/autumn-web/src/widgets/` (plan D7). Adding a widget without a story fails
/// this gate; removing a widget without pruning its story fails the reverse
/// direction.
const EXPECTED_STORY_SLUGS: &[&str] = &[
    "alert",
    "avatar",
    "badge",
    "breadcrumb",
    "card",
    // Native choice inputs (`autumn_web::form`, #3405).
    "choice-controls",
    "confirm-action",
    "data-table",
    "drawer",
    "dropdown-menu",
    // Form field wrapper (`autumn_web::form`, #3395), not a widget fn.
    "field",
    // `autumn_web::a11y` primitives (#3398).
    "accessible-primitives",
    "accordion",
    "hero",
    "locale-switcher",
    "modal",
    // Native inputs (`autumn_web::form`, #3405).
    "native-inputs",
    "nav-bar",
    "nav-link",
    // `ui::pagination` (#3398).
    "pagination",
    "popover",
    "property-list",
    // Select with optgroup, multiple and the opt-in style (#3409).
    "select",
    "stat-card",
    "tabs",
    "theme-toggle",
    "toast",
    "tooltip",
    // The small display set (#3406).
    "avatar-group",
    "button",
    "button-group",
    "empty-state",
    "kbd",
    "meter",
    "progress",
    "separator",
    "skeleton",
    "spinner",
    // Password and one-time code (`autumn_web::form`, #3412).
    "sign-in-inputs",
];

/// Slugs of stories for feature-gated modules (#3398).
fn expected_story_slugs() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut slugs = EXPECTED_STORY_SLUGS.to_vec();
    #[cfg(feature = "flash")]
    slugs.push("flash");
    #[cfg(feature = "wizard")]
    slugs.push("wizard-progress");
    // `storage::form_helper` (#3411).
    #[cfg(feature = "storage")]
    slugs.push("direct-upload");
    // Widget families (#3408).
    #[cfg(feature = "widgets-search")]
    slugs.extend(["active-search", "autocomplete", "tags-input"]);
    #[cfg(feature = "widgets-social")]
    slugs.extend(["comment-thread", "infinite-feed", "reaction-controls"]);
    #[cfg(feature = "widgets-workflow")]
    slugs.extend([
        "bulk-actions",
        "transition-controls",
        "translated-transition-controls",
    ]);
    #[cfg(feature = "widgets-charts")]
    slugs.push("charts");
    slugs
}

#[test]
fn story_coverage_inventory_matches_registry() {
    let registry = stories::builtin();
    let actual: std::collections::BTreeSet<&str> =
        registry.stories().iter().map(Story::slug).collect();
    let expected_slugs = expected_story_slugs();

    for expected in &expected_slugs {
        assert!(
            actual.contains(expected),
            "widget `{expected}` has no builtin story — add a story! for it in \
             crates/autumn-web/src/stories/builtin.rs"
        );
    }
    for slug in &actual {
        assert!(
            expected_slugs.contains(slug),
            "builtin story `{slug}` is missing from EXPECTED_STORY_SLUGS — add it to the \
             inventory in crates/autumn-web/tests/integration/stories.rs (or remove the stale story)"
        );
    }
}

// ── T11 (AC9, R1): coverage gate part 2 — fn-name scan of src/widgets/ ──

/// True when `needle` occurs in `haystack` as a standalone identifier — i.e.
/// not merely as a substring of a longer identifier (`card` inside
/// `stat_card`, `search` inside `active_search`). Both neighbouring bytes
/// must be non-identifier chars (`[^A-Za-z0-9_]`) or the string edge.
fn contains_identifier(haystack: &str, needle: &str) -> bool {
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(offset) = haystack[from..].find(needle) {
        let start = from + offset;
        let end = start + needle.len();
        let boundary_before = start == 0 || !is_ident_byte(bytes[start - 1]);
        let boundary_after = end == bytes.len() || !is_ident_byte(bytes[end]);
        if boundary_before && boundary_after {
            return true;
        }
        from = start + 1;
    }
    false
}

#[test]
fn contains_identifier_requires_identifier_boundaries() {
    // Positive: true identifier occurrences (call sites, imports).
    assert!(contains_identifier("let x = card(&config);", "card"));
    assert!(contains_identifier(
        "use autumn_web::widgets::{tabs};",
        "tabs"
    ));
    assert!(contains_identifier("card", "card"));
    // Negative: substrings of longer identifiers must NOT count — these are
    // exactly the false-positive channels of a raw `contains` gate.
    assert!(!contains_identifier("stat_card(&config)", "card"));
    assert!(!contains_identifier("CardConfig::new()", "card"));
    assert!(!contains_identifier("active_search(&config)", "search"));
    assert!(!contains_identifier("modal_close_button(..)", "modal"));
    assert!(!contains_identifier("nav_link_matched(..)", "nav_link"));
    assert!(!contains_identifier("data_table(&config)", "table"));
}

/// Read a file relative to the `autumn` crate root, with LF line endings.
/// A Windows checkout can have CRLF.
fn read_crate_file(path: &str) -> String {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(manifest_dir.join(path))
        .unwrap_or_else(|err| panic!("failed to read {path}: {err}"))
        .replace("\r\n", "\n")
}

/// Names of the top-level items that start with `prefix` (for example
/// `"pub fn "`) in the production part of `source`.
///
/// Only column-0 items count, so methods are not included. The scan stops at
/// `mod tests {` and ignores `//` comments.
fn top_level_items(source: &str, prefix: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in source.lines().take_while(|l| l.trim() != "mod tests {") {
        let code = line.split("//").next().unwrap_or("");
        if let Some(rest) = code.strip_prefix(prefix) {
            let name_len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let name = &rest[..name_len];
            if !name.is_empty() {
                names.push(name.to_owned());
            }
        }
    }
    names
}

/// All builtin story sources, joined.
fn all_story_sources() -> String {
    stories::builtin()
        .stories()
        .iter()
        .map(Story::source)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Source files whose top-level `pub fn`s each need a story.
fn render_fn_sources() -> Vec<String> {
    // `ui::pagination`, `flash` and `wizard` joined in #3398.
    let mut files = widget_module_files();
    files.push("src/ui/pagination.rs".to_owned());
    #[cfg(feature = "flash")]
    files.push("src/flash.rs".to_owned());
    #[cfg(feature = "wizard")]
    files.push("src/wizard.rs".to_owned());
    files
}

/// The directories that hold widget modules, from the autumn-web root. The
/// widgets are moving to autumn-ui, so the gate reads both.
// autumn-ui first: an autumn-web module of the same name is only an adapter.
const WIDGET_DIRS: &[&str] = &["../autumn-ui/src/widgets", "src/widgets"];

/// Every `.rs` file in each of [`WIDGET_DIRS`] (#3408). The gate lists the
/// directories, so a new module is scanned without an edit here.
fn widget_module_files() -> Vec<String> {
    let mut files = Vec::new();
    for dir_name in WIDGET_DIRS {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir_name);
        files.extend(
            std::fs::read_dir(&dir)
                .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
                .map(|entry| entry.expect("dir entry").path())
                .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("rs"))
                .map(|path| {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .expect("file name");
                    format!("{dir_name}/{name}")
                }),
        );
    }
    files.sort();
    files
}

/// The widget directory and module of `file`, when it is a widget module.
fn widget_module(file: &str) -> Option<(&'static str, &str)> {
    WIDGET_DIRS.iter().find_map(|dir| {
        let module = file
            .strip_prefix(dir)?
            .strip_prefix('/')?
            .strip_suffix(".rs")?;
        Some((*dir, module))
    })
}

/// The family feature (`widgets-*`) that gates `<dir>/<module>.rs`, read
/// from the `#[cfg(feature = "...")]` line above `mod <module>;` in that
/// directory's `mod.rs`. A core module has only the `maud` gate, so it has
/// none.
fn widget_module_feature((dir, module): (&str, &str)) -> Option<String> {
    let mod_rs = read_crate_file(&format!("{dir}/mod.rs"));
    let lines: Vec<&str> = mod_rs.lines().collect();
    let decl = format!("mod {module};");
    let at = lines.iter().position(|l| l.trim() == decl)?;
    lines[..at]
        .iter()
        .rev()
        .take_while(|l| l.trim_start().starts_with("#["))
        .find_map(|l| {
            let rest = l.split("feature = \"").nth(1)?;
            let feature = rest.split('"').next()?;
            feature.starts_with("widgets-").then(|| feature.to_owned())
        })
}

/// True when this test build has the widget family `feature` on.
fn widget_family_enabled(feature: &str) -> bool {
    match feature {
        "widgets-search" => cfg!(feature = "widgets-search"),
        "widgets-social" => cfg!(feature = "widgets-social"),
        "widgets-workflow" => cfg!(feature = "widgets-workflow"),
        "widgets-charts" => cfg!(feature = "widgets-charts"),
        other => panic!("unknown widget feature `{other}`: add it to `widget_family_enabled`"),
    }
}

#[test]
fn every_public_widget_fn_is_exercised_by_a_story() {
    let all_sources = all_story_sources();
    // A story for a feature-off family is not in the registry. Its source
    // text is still in builtin.rs, so the gate checks that text instead.
    let builtin_source = read_crate_file("src/stories/builtin.rs");
    let mut widget_fns = 0;
    for file in render_fn_sources() {
        let fns = top_level_items(&read_crate_file(&file), "pub fn ");
        let module = widget_module(&file);
        if module.is_some() {
            widget_fns += fns.len();
        }
        let feature = module.and_then(widget_module_feature);
        let (stories, place) = match &feature {
            Some(f) if !widget_family_enabled(f) => (&builtin_source, "builtin.rs source"),
            _ => (&all_sources, "registered stories"),
        };
        if module.is_none() {
            assert!(!fns.is_empty(), "{file} scan looks broken; found no pub fn");
        }

        let missing: Vec<&String> = fns
            .iter()
            .filter(|name| !contains_identifier(stories, name))
            .collect();
        assert!(
            missing.is_empty(),
            "{file}: fn(s) with no story mentioning them in the {place}: {missing:?}\n\
             Add a story!{{}} block that calls them in crates/autumn-web/src/stories/builtin.rs and, for a \
             new top-level widget, add its slug to EXPECTED_STORY_SLUGS in \
             crates/autumn-web/tests/integration/stories.rs."
        );
    }
    // 79 widget fns when the split landed (#3408).
    assert!(
        widget_fns >= 79,
        "the widget module scan looks broken; found only {widget_fns} pub fns"
    );
}

/// Type-state markers in `a11y.rs`. They have no markup of their own.
const A11Y_MARKER_TYPES: &[&str] = &["NoLabel", "Labeled"];

#[test]
fn every_a11y_primitive_is_exercised_by_a_story() {
    let all_sources = all_story_sources();
    let primitives: Vec<String> = top_level_items(&read_crate_file("src/a11y.rs"), "pub struct ")
        .into_iter()
        .filter(|name| !A11Y_MARKER_TYPES.contains(&name.as_str()))
        .collect();
    assert!(
        primitives.len() >= 10,
        "a11y.rs scan looks broken; found only {primitives:?}"
    );
    let missing: Vec<&String> = primitives
        .iter()
        .filter(|name| !contains_identifier(&all_sources, name))
        .collect();
    assert!(
        missing.is_empty(),
        "a11y primitive(s) with no story: {missing:?}. Use them in the \
         \"Accessible primitives\" story in crates/autumn-web/src/stories/builtin.rs."
    );
}

// ── #3398: every interactive story has a browser keyboard test ──────────

/// Markup that needs `autumn-widgets.js` or a CSS state to work. A story
/// whose render contains one of these is interactive.
const INTERACTIVE_MARKERS: &[&str] = &[
    "data-autumn-",
    "data-modal-open",
    "data-drawer-open",
    "data-popover-toggle",
    "autumn-flash__dismiss-toggle",
];

/// Stories with a `keyboard_<slug>` test in `stories_browser.rs`.
/// `active-search` has no marker. It is here because typing drives it.
const KEYBOARD_STORY_SLUGS: &[&str] = &[
    "accessible-primitives",
    "accordion",
    "active-search",
    "autocomplete",
    // `data-autumn-busy` (#3406).
    "button",
    "choice-controls",
    "confirm-action",
    "direct-upload",
    "drawer",
    "dropdown-menu",
    "flash",
    "modal",
    "nav-bar",
    "popover",
    "select",
    // Paste into the OTP field and the reveal toggle (#3412).
    "sign-in-inputs",
    "tabs",
    // Tags mode of the combobox (#3410).
    "tags-input",
    "theme-toggle",
    "toast",
    "tooltip",
];

/// Keyboard stories that a feature can turn off: `flash`, the
/// `widgets-search` stories (#3408), and `direct-upload` (`storage`).
const FEATURE_GATED_KEYBOARD_SLUGS: &[&str] = &[
    "flash",
    "active-search",
    "autocomplete",
    "tags-input",
    "direct-upload",
];

/// The browser test fn name for `slug`.
fn keyboard_test_name(slug: &str) -> String {
    format!("keyboard_{}", slug.replace('-', "_"))
}

#[test]
fn every_interactive_story_has_a_keyboard_test() {
    let registry = stories::builtin();
    let browser_suite = read_crate_file("tests/integration/stories_browser.rs");

    for story in registry.stories() {
        let html = story
            .render()
            .unwrap_or_else(|err| panic!("story `{}` failed: {err}", story.slug()))
            .into_string();
        if let Some(marker) = INTERACTIVE_MARKERS.iter().find(|m| html.contains(*m)) {
            assert!(
                KEYBOARD_STORY_SLUGS.contains(&story.slug()),
                "story `{}` is interactive (`{marker}`) but has no keyboard test. Add \
                 `async fn {}()` to crates/autumn-web/tests/integration/stories_browser.rs and the slug \
                 to KEYBOARD_STORY_SLUGS.",
                story.slug(),
                keyboard_test_name(story.slug()),
            );
        }
    }

    for slug in KEYBOARD_STORY_SLUGS {
        if !registry.stories().iter().any(|s| s.slug() == *slug) {
            // A story is absent when its feature is off.
            assert!(
                FEATURE_GATED_KEYBOARD_SLUGS.contains(slug),
                "KEYBOARD_STORY_SLUGS names unknown story `{slug}`"
            );
            continue;
        }
        let name = keyboard_test_name(slug);
        assert!(
            browser_suite.contains(&format!(
                "#[ignore = \"requires Chromium\"]\nasync fn {name}() {{"
            )),
            "stories_browser.rs has no browser test `async fn {name}()` for story `{slug}`"
        );
    }
}

// ── #3398: the browser gate runs in CI and is documented ─────────────────

/// Paths that must start the widget browser workflow (issue #3398).
const BROWSER_GATE_PATHS: &[&str] = &[
    "crates/autumn-web/src/widgets/**",
    "crates/autumn-web/src/ui/**",
    "crates/autumn-ui/**",
    "crates/autumn-web/vendor/autumn-widgets.js",
    "crates/autumn-web/vendor/autumn-widgets-search.js",
    "crates/autumn-web/src/stories/**",
    "crates/autumn-web/src/htmx.rs",
    "crates/autumn-web/tests/integration/widgets_toast_browser.rs",
    "crates/autumn-web/tests/integration/widgets_popover_browser.rs",
    "crates/autumn-web/tests/integration/widgets_tooltip_browser.rs",
    "crates/autumn-web/tests/integration/widgets_drawer_browser.rs",
    "crates/autumn-web/src/widget_pack.rs",
    "crates/autumn-web/src/plugin_conformance/**",
    "crates/autumn-plugin-reference/src/**",
];

#[test]
fn widget_browser_workflow_runs_on_widget_changes() {
    let workflow = read_crate_file("../../.github/workflows/widgets-browser.yml");
    for trigger in ["pull_request:", "push:"] {
        assert!(
            workflow.contains(trigger),
            "workflow has no `{trigger}` trigger"
        );
    }
    for path in BROWSER_GATE_PATHS {
        // Once in the `pull_request` filter and once in the `push` filter.
        assert!(
            workflow.matches(&format!("\"{path}\"")).count() >= 2,
            "widgets-browser.yml does not run on changes to {path} for both triggers"
        );
    }
    for suite in [
        "stories_browser",
        "widgets_keyboard_browser",
        "widgets_toast_browser",
        "widgets_popover_browser",
        "widgets_tooltip_browser",
        "widgets_drawer_browser",
        "widget_pack_browser",
    ] {
        assert!(
            workflow.contains(&format!(
                "--test integration_tests {suite} -- --include-ignored"
            )),
            "widgets-browser.yml does not run the `{suite}` browser suite"
        );
    }
    let publish = read_crate_file("../../.github/workflows/publish-gate.yml");
    assert!(
        publish.contains("widgets_popover_browser -- --include-ignored"),
        "publish-gate.yml does not run the popover browser suite (#3402)"
    );
    // A filter that matches nothing exits 0. Each suite needs a count check.
    assert!(
        workflow.contains("the_swatch_pack_passes_widget_browser_conformance -- --include-ignored"),
        "widgets-browser.yml does not run the reference widget pack (#3400)"
    );
    assert!(
        workflow.matches("passed' ").count() >= 8,
        "widgets-browser.yml must check a non-zero pass count for each suite"
    );
}

#[test]
fn widget_browser_gate_is_documented() {
    for doc in ["../../CONTRIBUTING.md", "../../CLAUDE.md"] {
        let text = read_crate_file(doc);
        assert!(
            text.contains("widgets-browser"),
            "{doc} does not document the widget browser gate (widgets-browser.yml)"
        );
    }
}

// ── T12 (AC1): stories are zero-arg pure fn pointers ─────────────────────

fn zero_arg_demo() -> maud::Markup {
    maud::html! { p { "pure" } }
}

#[test]
fn stories_are_zero_arg_fn_pointers() {
    // `Story::new` accepts only a plain `fn() -> Markup` pointer, so a story
    // can never smuggle in a Db handle, AppState, or request data. (The
    // negative half — a capturing block failing to compile — is the trybuild
    // case tests/compile-fail/story_captures_environment.rs.)
    let render: fn() -> maud::Markup = zero_arg_demo;
    let story = Story::new("Test", "Pure", zero_arg_demo, "zero_arg_demo()");
    assert_eq!(
        story
            .render()
            .expect("zero-arg story renders")
            .into_string(),
        render().into_string()
    );
}

// ── T13 (AC5/AC6): config defaults off + layers by profile + env override ─

#[test]
fn stories_config_defaults_off_and_layers_by_profile() {
    assert!(
        !AutumnConfig::default().stories.enabled,
        "stories gallery must be off by default"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        r"
[stories]
enabled = false

[profile.dev.stories]
enabled = true
",
    )
    .expect("write autumn.toml");
    let manifest_dir = dir.path().to_str().unwrap();

    let dev = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", manifest_dir)
        .with("AUTUMN_ENV", "dev");
    assert!(
        AutumnConfig::load_with_env(&dev)
            .expect("dev config loads")
            .stories
            .enabled,
        "[profile.dev.stories] enabled = true must win over the base in dev"
    );

    let prod = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", manifest_dir)
        .with("AUTUMN_ENV", "prod");
    assert!(
        !AutumnConfig::load_with_env(&prod)
            .expect("prod config loads")
            .stories
            .enabled,
        "base enabled = false must hold in prod when only dev overrides"
    );

    // Env override wins in any profile.
    let empty_dir = tempfile::tempdir().expect("tempdir");
    let env_override = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", empty_dir.path().to_str().unwrap())
        .with("AUTUMN_ENV", "prod")
        .with("AUTUMN_STORIES__ENABLED", "true");
    assert!(
        AutumnConfig::load_with_env(&env_override)
            .expect("env-override config loads")
            .stories
            .enabled,
        "AUTUMN_STORIES__ENABLED=true must enable the gallery"
    );
}

// ── T14 (AC2, R2): the snippet is provably the code that rendered ────────

#[test]
fn story_macro_source_is_the_executed_code() {
    let story = story! {
        "Test",
        "Fidelity",
        {
            // fidelity-comment: proves byte-level source capture
            maud::html! { p { "fidelity-proof" } }
        }
    };

    let rendered = story
        .render()
        .expect("fidelity story renders")
        .into_string();
    assert!(
        rendered.contains("fidelity-proof"),
        "the block must be executed for the live render: {rendered}"
    );

    assert_eq!(story.group(), "Test");
    assert_eq!(story.name(), "Fidelity");
    assert_eq!(story.slug(), "fidelity");

    assert!(
        story
            .source()
            .contains("// fidelity-comment: proves byte-level source capture"),
        "comments must survive into the snippet (source-text capture, not token \
         reconstruction): {}",
        story.source()
    );
    assert!(
        story
            .source()
            .contains(r#"maud::html! { p { "fidelity-proof" } }"#),
        "the snippet must contain the exact expression text that rendered: {}",
        story.source()
    );
}

// ── T15 (AC7): gallery extend + builtin-free constructor ─────────────────

#[test]
fn gallery_extend_and_builtin_free_constructor() {
    // Pins the prelude re-exports too (plan §4.9).
    use autumn_web::prelude::{StoryGallery as PreludeStoryGallery, story as prelude_story};

    assert!(
        PreludeStoryGallery::new().stories().is_empty(),
        "StoryGallery::new() must start builtin-free"
    );

    let builtin_count = stories::builtin().stories().len();
    let custom = prelude_story! {
        "App",
        "Team badge",
        {
            maud::html! { span { "custom widget" } }
        }
    };
    let gallery = StoryGallery::builtin().extend([custom]);
    assert_eq!(
        gallery.stories().len(),
        builtin_count + 1,
        "extend must append to the builtin set"
    );
    assert!(
        gallery.stories().iter().any(|s| s.slug() == "team-badge"),
        "extended custom story must be present under its slug"
    );

    // The registry type is also part of the public surface.
    let registry: StoryRegistry = StoryRegistry::new(vec![prelude_story! {
        "App",
        "Solo",
        {
            maud::html! { p { "solo" } }
        }
    }]);
    assert_eq!(registry.stories().len(), 1);
}
