//! `autumn a11y verify` — a build-time accessibility audit of raw `html!`
//! markup.
//!
//! The typed primitives in [`autumn_web::a11y`] discharge every accessible-name
//! obligation **at compile time**: an alt-less image or an unlabeled field
//! written through them does not compile. Code that uses those primitives is
//! therefore already proven and is intentionally *not* re-scanned here.
//!
//! This pass covers the escape hatch the type system cannot see: raw markup
//! written directly in a `maud::html! { … }` block, which bypasses the typed
//! primitives entirely. There is no walkable widget tree at runtime, so this is
//! an honest best-effort **static** scan of the `html!` token streams found in
//! the project's `.rs` files — the same token-descent strategy `autumn i18n
//! check` uses to find `t!` calls nested inside `html!`.
//!
//! # Scope and limitations
//!
//! `verify` is a build-time **static** scanner over raw `maud::html!` bodies
//! that applies the WCAG rules below (`image-alt` 1.1.1, `label` 1.3.1 / 3.3.2,
//! `button-name` / `link-name` 4.1.2). It is **best-effort and advisory**: it
//! parses maud markup heuristically at the token level and deliberately errs
//! toward *not* failing on anything it cannot statically resolve — unresolved
//! splices, complex Rust expressions, and non-maud `html!` macros are skipped
//! rather than guessed at. It should never fail valid markup, but it can
//! therefore *miss* a defect in exotic markup (a miss is acceptable by design),
//! so its raw-`html!` findings are advisory-grade signal, not a proof of
//! accessibility. The complete, by-construction guarantee lives in the typed
//! primitives in [`autumn_web::a11y`], where an accessible
//! name is a compile-time type obligation proven by `trybuild`; this scanner is
//! only the escape-hatch net over raw hand-written `html!`.
//!
//! # Ruleset (first slice)
//!
//! Findings reuse the WCAG success-criterion numbers, rule identifiers, and
//! [`Severity`] semantics of the runtime [`autumn check --a11y`](crate::check)
//! lint, applied to static source instead of rendered HTML:
//!
//! - **`image-alt`** — an `<img>` with no `alt` attribute (WCAG 1.1.1, Serious).
//! - **`label`** — an `<input>`/`<select>`/`<textarea>` with no associated
//!   `<label for=…>`, `aria-label`, or `aria-labelledby` (WCAG 1.3.1 / 3.3.2 /
//!   4.1.2, Serious).
//! - **`button-name`** — a `<button>` with no text content and no
//!   `aria-label`/`aria-labelledby` (WCAG 4.1.2, Serious).
//! - **`link-name`** — an `<a>` with an `href` but no text content and no
//!   `aria-label`/`aria-labelledby` (WCAG 2.4.4 / 4.1.2, Serious).
//!
//! # Route attribution
//!
//! A file and a line say where a defect is; a route says which page it breaks.
//! The scan reads the route attribute macros (`#[get("/settings")]`,
//! `#[post(..)]`, …) out of the same token stream, indexes every function and
//! the free functions it calls, then walks out from each handler to the markup
//! it reaches — so a defect in a shared partial names the routes that reach it. The manifest carries the result three ways: a `routes` array of
//! per-route `pass`/`fail`, a `routes` list on each finding, and a `wcag`
//! rollup keyed by success criterion.
//!
//! The walk is as conservative as the scanner: a call is followed only when the
//! called name is defined exactly once in the scope the call can see — the
//! helpers at the top of the caller's body, then the free items. A turbofish
//! call and a function passed by name are followed. Method calls,
//! type-qualified associated calls and names that the function binds are not
//! resolved. An item or a statement under a `cfg` or `cfg_attr` that is false
//! for the crate's features is skipped. The path is the one
//! **declared** on the handler (mount-time
//! prefixes are applied at runtime). So `status: "pass"` means no finding was
//! attributed to that route, not that the page is proven clean — the summary's
//! `unrouted` count qualifies it. An unattributed finding is still a finding:
//! the exit code is computed from severities alone, so attribution reports and
//! never gates.
//!
//! # How the `cfg` reader works
//!
//! The scan parses each file with `syn` (issue #3458). Each `#[cfg]` or
//! `#[cfg_attr]` gates the AST node that it is on. The node can be an item, a
//! statement, an expression, a match arm, a field or a variant.
//!
//! - The scan reads a macro body as Rust when the body parses as Rust.
//! - A `#![cfg(…)]` that is off takes out its file, module, function or block.
//! - A `mod name;` under a `cfg` that is off takes out the module files.
//! - In `cfg_if!`, the scan keeps only the branch that builds.
//!
//! The scan solves the features as `cargo build --workspace` solves them:
//!
//! - A `--features` name is on in each crate that declares it.
//! - A crate turns on the features that it asks for in a path dependency of
//!   the same workspace.
//! - A target table counts when its `cfg` or its triple matches the host.
//! - Resolver 1 also counts dev and build dependencies.
//!
//! Known limits. Each one can lose or keep an attribution. None changes a
//! finding or the exit code:
//!
//! - When `syn` cannot parse a file, the scan reads its tokens. It also reads
//!   the tokens of a macro body that is not Rust. The token reader finds the
//!   end of a gated node by heuristics.
//! - A crate outside the scan root turns on no features in the scan.
//! - The scan does not follow a `mod` with a `#[path]` attribute.
//!
//! Like `autumn i18n check`, the scanner does not resolve types, and
//! deliberately errs toward *not* flagging anything it cannot statically
//! resolve — so it never breaks CI on a false positive:
//!
//! - A **spliced** value (`(expr)`) is unknowable, so an element whose relevant
//!   attribute/content is a splice is skipped. In particular a typed primitive
//!   spliced in as `(Img::new(src, alt))` is a `(expr)` group, not an `img`
//!   element, and is never flagged.
//! - Markup inside a `@if` / `@for` / `@match` control block is still scanned
//!   for elements, but a `<label for=…>`/`id` association that a splice makes
//!   unresolvable suppresses the corresponding `label` finding rather than
//!   risking a false positive.
//! - Only maud/autumn `html!` markup is analyzed. A different `html!` macro
//!   (e.g. a Yew/JSX island using `<tag>…</tag>` angle-bracket syntax) is
//!   detected and skipped wholesale — maud never uses JSX tags, so parsing such
//!   a body as maud would misread `<button></button>` as an empty `button` and
//!   fire a false `button-name`.
//!
//! [`Severity`]: crate::check::Severity

mod analysis;
mod bindings;
mod calls;
mod features;
mod gates;
mod markup;
mod markup_control;
mod markup_element;
mod output;
mod report;
mod route_cfg;
mod route_graph;
mod routes;
mod scanner;
mod source;

pub use self::output::run_in_with;
pub use self::report::{A11yVerifyOptions, OutputFormat};

#[cfg(test)]
pub use self::scanner::scan_project;

#[cfg(test)]
mod tests;
