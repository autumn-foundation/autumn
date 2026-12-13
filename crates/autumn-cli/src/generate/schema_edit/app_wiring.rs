//! Edit the app builder: mail previews, remember-me middleware, jobs and
//! policies.

use super::cargo_features::remove_single_line;

// ── Mail preview wiring ───────────────────────────────────────────────────

/// Insert or augment a `.mail_previews(mail_previews![...])` call in the app
/// builder chain inside `src/main.rs`.
///
/// - If `mail_previews![` already exists, `mailer_type` is appended to its
///   type list (idempotent when already present).
/// - Otherwise, a new `.mail_previews(mail_previews![mailer_type])` call is
///   inserted immediately before the first `.run()` line in the builder chain.
///
/// Returns `existing` unchanged when neither injection point can be found.
#[must_use]
pub fn add_mail_preview_to_app(existing: &str, mailer_type: &str) -> String {
    const PREVIEW_MACRO: &str = "mail_previews![";
    existing.find(PREVIEW_MACRO).map_or_else(
        || insert_mail_previews_call(existing, mailer_type),
        |macro_start| {
            augment_mail_previews_list(existing, macro_start + PREVIEW_MACRO.len(), mailer_type)
        },
    )
}

/// Splice `entry` into the body of a `macro![...]` call starting at `body_start`.
///
/// Idempotent: returns `existing` unchanged if `entry` is already present.
/// Returns `existing` unchanged if no closing `]` is found.
pub(super) fn splice_into_macro_body(existing: &str, body_start: usize, entry: &str) -> String {
    let rest = &existing[body_start..];
    let Some(end_offset) = rest.find(']') else {
        return existing.to_owned();
    };
    let body = &rest[..end_offset];

    if body.split(',').map(str::trim).any(|t| t == entry) {
        return existing.to_owned();
    }

    // Drop a trailing comma (rustfmt adds one to multi-line bodies) so the result is not
    // `a,, b`.
    let trimmed_body = body.trim().trim_end_matches(',');
    let separator = if trimmed_body.is_empty() { "" } else { ", " };
    let new_body = format!("{trimmed_body}{separator}{entry}");
    [
        &existing[..body_start],
        &new_body,
        &existing[body_start + end_offset..],
    ]
    .concat()
}

/// Append `mailer_type` inside an already-present `mail_previews![...]`.
pub(super) fn augment_mail_previews_list(
    existing: &str,
    body_start: usize,
    mailer_type: &str,
) -> String {
    splice_into_macro_body(existing, body_start, mailer_type)
}

/// Insert `line_to_insert` (without trailing newline) before the first `.run()`
/// line in an `AppBuilder` chain, preserving the same indentation.
///
/// Returns `existing` unchanged when no `.run()` line can be found.
pub(super) fn insert_before_run_call(existing: &str, line_to_insert: &str) -> String {
    let mut out = String::with_capacity(existing.len() + line_to_insert.len() + 4);
    let mut inserted = false;
    for line in existing.lines() {
        let trimmed = line.trim_start();
        if !inserted && trimmed.starts_with(".run()") {
            let indent_len = line.len() - trimmed.len();
            let indent = &line[..indent_len];
            out.push_str(indent);
            out.push_str(line_to_insert);
            out.push('\n');
            inserted = true;
        }
        out.push_str(line);
        out.push('\n');
    }
    // lines() doesn't yield the trailing empty segment that split('\n') would,
    // so remove the surplus '\n' only when the original had no trailing newline.
    if !existing.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

// ── Remember-me middleware wiring (issue #1397) ──────────────────────────────

/// The Tower layer that consumes a remember cookie and rotates it into a
/// session, auto-wired into the `AppBuilder` chain by `autumn generate auth`.
pub(super) const REMEMBER_LAYER_CALL: &str =
    ".layer(axum::middleware::from_fn(routes::auth::remember_me))";
/// The startup hook that hands the remember middleware the pool + resolved
/// `[auth.remember]` config.
pub(super) const REMEMBER_STARTUP_CALL: &str = ".on_startup(routes::auth::remember_me_startup)";

/// Inject the remember-me middleware layer and its startup hook into the
/// `AppBuilder` chain in `src/main.rs`, immediately before `.run()`.
///
/// Idempotent: a no-op when the layer is already present, and (like the jobs /
/// mail-preview injectors) a no-op when no standalone `.run()` line can be found
/// — a single-line builder chain is left untouched.
#[must_use]
pub fn add_remember_middleware_to_app(existing: &str) -> String {
    if existing.contains(REMEMBER_LAYER_CALL) {
        return existing.to_owned();
    }
    let with_startup = insert_before_run_call(existing, REMEMBER_STARTUP_CALL);
    insert_before_run_call(&with_startup, REMEMBER_LAYER_CALL)
}

/// Inverse of [`add_remember_middleware_to_app`] (`autumn destroy`, issue #1048).
///
/// Removes the two injected builder-call lines (whatever indentation they
/// carry), restoring `src/main.rs` exactly. A no-op when neither line is
/// present.
#[must_use]
pub fn remove_remember_middleware_from_app(existing: &str) -> String {
    let is_injected = |l: &str| {
        let t = l.trim();
        t == REMEMBER_LAYER_CALL || t == REMEMBER_STARTUP_CALL
    };
    if !existing.lines().any(is_injected) {
        return existing.to_owned();
    }
    let kept: Vec<&str> = existing.lines().filter(|l| !is_injected(l)).collect();
    let mut out = kept.join("\n");
    if existing.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Insert `.mail_previews(mail_previews![mailer_type])` before `.run()`.
pub(super) fn insert_mail_previews_call(existing: &str, mailer_type: &str) -> String {
    insert_before_run_call(
        existing,
        &format!(".mail_previews(mail_previews![{mailer_type}])"),
    )
}

/// Inverse of [`add_mail_preview_to_app`] (`autumn destroy`, issue #1048).
///
/// Removes `mailer_type` from the `mail_previews![...]` list. If it was the
/// only entry, the whole freshly-inserted
/// `.mail_previews(mail_previews![...])` line is removed too, rather than
/// leaving an empty `mail_previews![]` call behind.
///
/// A no-op if there's no `mail_previews![...]`, or `mailer_type` isn't
/// currently listed.
///
/// Locates the whole `.mail_previews(mail_previews![...])` call by balanced-
/// paren scan (rather than assuming it stays on one line) when the list
/// empties out, so a project that ran the call through `rustfmt` — which
/// commonly wraps it across several lines once it has more than a couple of
/// mailer names — doesn't end up with a dangling, now-meaningless remnant
/// (issue #1048 PR review).
#[must_use]
pub fn remove_mail_preview_from_app(existing: &str, mailer_type: &str) -> String {
    const PREVIEW_MACRO: &str = "mail_previews![";
    const CALL_PREFIX: &str = ".mail_previews(";
    let Some((spliced, now_empty)) =
        remove_entry_from_bracketed_list(existing, PREVIEW_MACRO, mailer_type)
    else {
        return existing.to_owned();
    };
    if !now_empty {
        return spliced;
    }
    // It was the only entry: remove the whole call, whichever lines it spans.
    let Some(call_pos) = existing.find(CALL_PREFIX) else {
        return existing.to_owned();
    };
    let Some(call_end) = find_balanced_close_paren(existing, call_pos + CALL_PREFIX.len()) else {
        return existing.to_owned();
    };
    let start_line = existing[..call_pos].rfind('\n').map_or(0, |i| i + 1);
    let end_line = existing[call_end..]
        .find('\n')
        .map_or(existing.len(), |i| call_end + i + 1);
    let mut out = String::with_capacity(existing.len());
    out.push_str(&existing[..start_line]);
    out.push_str(&existing[end_line..]);
    out
}

/// Scan forward from `start` (the byte position just after an already-open
/// `(`, i.e. depth 1) for the matching closing paren, returning the index
/// just past it. `None` if the parens never balance (malformed/truncated
/// input — destroy never guesses).
pub(super) const fn find_balanced_close_paren(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Shared bracket-list-entry removal behind [`remove_job_entry`] and
/// [`remove_mail_preview_from_app`]: locate `macro_literal` (e.g.
/// `"jobs!["`), remove `entry` from its comma-separated body, and rejoin.
///
/// Returns `None` if the macro isn't present or `entry` isn't currently
/// listed (destroy never guesses at a partial match). Otherwise returns
/// `Some((new_content, list_is_now_empty))` — callers that need to collapse
/// or remove a now-meaningless surrounding call/function when the list
/// empties out (which one text becomes home to.. differs — `jobs![]`
/// removes a whole `fn`, `mail_previews![]` removes a call line) check the
/// `bool` and discard `new_content` in that case, matching
/// [`remove_dep_feature_in_section`]'s `collapse_to_bare` pattern for the
/// analogous Cargo-feature-list case.
///
/// [`remove_dep_feature_in_section`]: super::cargo_features::remove_dep_feature_in_section
pub(super) fn remove_entry_from_bracketed_list(
    existing: &str,
    macro_literal: &str,
    entry: &str,
) -> Option<(String, bool)> {
    let macro_start = existing.find(macro_literal)?;
    let body_start = macro_start + macro_literal.len();
    let rest = &existing[body_start..];
    let end_offset = rest.find(']')?;
    let body = &rest[..end_offset];
    let items: Vec<&str> = body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !items.contains(&entry) {
        return None;
    }
    let remaining: Vec<&str> = items.into_iter().filter(|s| s != &entry).collect();
    let now_empty = remaining.is_empty();
    let new_body = remaining.join(", ");
    let mut out = String::with_capacity(existing.len());
    out.push_str(&existing[..body_start]);
    out.push_str(&new_body);
    out.push_str(&existing[body_start + end_offset..]);
    Some((out, now_empty))
}

// ── Job registration helpers ──────────────────────────────────────────────

/// Inject `.jobs(jobs::registered_jobs())` into the `AppBuilder` chain in
/// `src/main.rs`, immediately before the `.run()` line.
///
/// Idempotent: if `.jobs(jobs::registered_jobs())` is already present the
/// function returns `existing` unchanged.  Returns `existing` unchanged when
/// no `.run()` line can be found.
#[must_use]
pub fn add_jobs_registration_to_app(existing: &str) -> String {
    const JOBS_CALL: &str = ".jobs(jobs::registered_jobs())";
    if existing.contains(JOBS_CALL) {
        return existing.to_owned();
    }
    insert_jobs_call(existing)
}

/// Insert `.jobs(jobs::registered_jobs())` before the first `.run()` line.
pub(super) fn insert_jobs_call(existing: &str) -> String {
    insert_before_run_call(existing, ".jobs(jobs::registered_jobs())")
}

/// Idempotently add `entry` (e.g. `"send_welcome_email::send_welcome_email"`)
/// to the `jobs![...]` macro invocation inside `src/jobs/mod.rs`.
///
/// If no `jobs![` call exists yet, the full `registered_jobs()` function is
/// appended.  If it already exists, only the new entry is spliced in (using
/// the same bracket-scan logic as `augment_routes_body` / `augment_mail_previews_list`).
/// Idempotent: a second call with the same entry is a no-op.
#[must_use]
pub fn augment_registered_jobs(existing: &str, entry: &str) -> String {
    const JOBS_MACRO: &str = "jobs![";
    existing.find(JOBS_MACRO).map_or_else(
        || {
            let trimmed = existing.trim_end();
            let sep = if trimmed.is_empty() { "" } else { "\n\n" };
            format!(
                "{trimmed}{sep}#[must_use]\npub fn registered_jobs() -> Vec<autumn_web::job::JobInfo> {{\n    autumn_web::jobs![{entry}]\n}}\n"
            )
        },
        |macro_start| {
            let body_start = macro_start + JOBS_MACRO.len();
            splice_jobs_list(existing, body_start, entry)
        },
    )
}

/// Splice `entry` into an already-present `jobs![...]` body.
pub(super) fn splice_jobs_list(existing: &str, body_start: usize, entry: &str) -> String {
    splice_into_macro_body(existing, body_start, entry)
}

/// Inverse of [`augment_registered_jobs`] (`autumn destroy`, issue #1048).
///
/// Removes `entry` from the `jobs![...]` list. If it was the only entry, the
/// whole freshly-generated `registered_jobs()` function (plus its
/// `#[must_use]` attribute and the blank separator line before it) is
/// removed too, rather than leaving an empty `jobs![]` behind.
///
/// A no-op if there's no `jobs![...]`, or `entry` isn't currently listed.
#[must_use]
pub fn remove_job_entry(existing: &str, entry: &str) -> String {
    const JOBS_MACRO: &str = "jobs![";
    let Some((spliced, now_empty)) = remove_entry_from_bracketed_list(existing, JOBS_MACRO, entry)
    else {
        return existing.to_owned();
    };
    if now_empty {
        remove_registered_jobs_fn(existing)
    } else {
        spliced
    }
}

/// Remove the whole `registered_jobs()` function [`augment_registered_jobs`]
/// generates when it creates one from scratch, plus its `#[must_use]`
/// attribute and one preceding blank separator line.
pub(super) fn remove_registered_jobs_fn(existing: &str) -> String {
    let lines: Vec<&str> = existing.lines().collect();
    let Some(fn_line_idx) = lines
        .iter()
        .position(|l| l.trim_start().starts_with("pub fn registered_jobs("))
    else {
        return existing.to_owned();
    };
    let start = if fn_line_idx > 0 && lines[fn_line_idx - 1].trim() == "#[must_use]" {
        fn_line_idx - 1
    } else {
        fn_line_idx
    };
    let Some(close_offset) = lines[fn_line_idx..].iter().position(|l| l.trim() == "}") else {
        return existing.to_owned();
    };
    let end = fn_line_idx + close_offset;

    let mut effective_start = start;
    if effective_start > 0 && lines[effective_start - 1].trim().is_empty() {
        effective_start -= 1;
    }

    let mut new_lines: Vec<&str> = Vec::with_capacity(lines.len());
    new_lines.extend_from_slice(&lines[..effective_start]);
    if end + 1 < lines.len() {
        new_lines.extend_from_slice(&lines[end + 1..]);
    }
    let mut out = new_lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Inverse of [`add_jobs_registration_to_app`] (`autumn destroy`, issue #1048).
///
/// Removes the `.jobs(jobs::registered_jobs())` line from the `AppBuilder`
/// chain. A no-op if it isn't present.
#[must_use]
pub fn remove_jobs_registration_from_app(existing: &str) -> String {
    const JOBS_CALL: &str = ".jobs(jobs::registered_jobs())";
    let lines: Vec<&str> = existing.lines().collect();
    let Some(idx) = lines.iter().position(|l| l.trim() == JOBS_CALL) else {
        return existing.to_owned();
    };
    remove_single_line(&lines, idx, existing.ends_with('\n'))
}

// ── Policy registration helpers (issue #1125) ────────────────────────────

/// The `.policy::<...>(...)` builder call registering `{pascal}`'s policy.
///
/// `model_path` is the fully-qualified path to the model type — either
/// `crate::models::<snake>::<Pascal>` (per-resource `src/models/<snake>.rs`) or
/// `crate::models::<Pascal>` (single-file `src/models.rs`). The `crate::policies`
/// path is layout-independent (policies always live in `src/policies/<snake>.rs`).
pub(super) fn policy_registration_call(model_path: &str, pascal: &str, snake: &str) -> String {
    format!(".policy::<{model_path}, _>(crate::policies::{snake}::{pascal}Policy)")
}

/// The `.scope::<...>(...)` builder call registering `{pascal}`'s scope.
pub(super) fn scope_registration_call(model_path: &str, pascal: &str, snake: &str) -> String {
    format!(".scope::<{model_path}, _>(crate::policies::{snake}::{pascal}Scope)")
}

/// Whether `line` is the `.policy::<...>(...)` registration for `{pascal}`,
/// keyed on the layout-independent `crate::policies::<snake>::<Pascal>Policy`
/// suffix so it matches regardless of which model-file layout produced the
/// (variable) `crate::models::…` type argument — important for destroy, which
/// may run after the model (and thus the knowledge of its layout) is gone.
///
/// Accepts both the current unit-struct spelling and the
/// `{Pascal}Policy::default()` spelling emitted before this generator started
/// writing plain unit-struct literals (clippy's `default_constructed_unit_structs`):
/// a project generated by an older CLI still has the `::default()` form on
/// disk, and both `autumn destroy` and a re-run `autumn generate scaffold`
/// idempotency check need to recognize it as the existing registration rather
/// than leaving it orphaned or duplicating it.
pub(super) fn is_policy_registration_line(line: &str, pascal: &str, snake: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with(".policy::<")
        && (trimmed.ends_with(&format!("(crate::policies::{snake}::{pascal}Policy)"))
            || trimmed.ends_with(&format!(
                "(crate::policies::{snake}::{pascal}Policy::default())"
            )))
}

/// Whether `line` is the `.scope::<...>(...)` registration for `{pascal}` — see
/// [`is_policy_registration_line`], including its legacy `::default()` spelling.
pub(super) fn is_scope_registration_line(line: &str, pascal: &str, snake: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with(".scope::<")
        && (trimmed.ends_with(&format!("(crate::policies::{snake}::{pascal}Scope)"))
            || trimmed.ends_with(&format!(
                "(crate::policies::{snake}::{pascal}Scope::default())"
            )))
}

/// Inject `.policy::<...>(...)` and `.scope::<...>(...)` for `{pascal}` into
/// the `AppBuilder` chain in `src/main.rs`, immediately before the `.run()`
/// line (issue #1125). `model_path` is the fully-qualified model type path,
/// honoring the project's model-file layout (see [`policy_registration_call`]).
///
/// Idempotent: if `{pascal}`'s policy registration is already present the
/// function returns `existing` unchanged. Returns `existing` unchanged when no
/// `.run()` line can be found.
#[must_use]
pub fn add_policy_registration_to_app(
    existing: &str,
    model_path: &str,
    pascal: &str,
    snake: &str,
) -> String {
    if existing
        .lines()
        .any(|l| is_policy_registration_line(l, pascal, snake))
    {
        return existing.to_owned();
    }
    let with_policy = insert_before_run_call(
        existing,
        &policy_registration_call(model_path, pascal, snake),
    );
    insert_before_run_call(
        &with_policy,
        &scope_registration_call(model_path, pascal, snake),
    )
}

/// Inverse of [`add_policy_registration_to_app`] (`autumn destroy`, issue #1048).
///
/// Removes the `.policy::<...>(...)` and `.scope::<...>(...)` lines for
/// `{pascal}` from the `AppBuilder` chain. A no-op if neither is present.
/// Unlike [`remove_jobs_registration_from_app`] (which shares one `.jobs(...)`
/// call across every job), each resource carries its own pair of registration
/// lines keyed by its type, so removal is per-resource — no sibling
/// directory check is needed.
#[must_use]
pub fn remove_policy_registration_from_app(existing: &str, pascal: &str, snake: &str) -> String {
    let is_reg = |l: &str| {
        is_policy_registration_line(l, pascal, snake)
            || is_scope_registration_line(l, pascal, snake)
    };
    if !existing.lines().any(is_reg) {
        return existing.to_owned();
    }
    let kept: Vec<&str> = existing.lines().filter(|l| !is_reg(l)).collect();
    let mut out = kept.join("\n");
    if existing.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}
