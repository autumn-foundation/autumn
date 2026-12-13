//! Edit the app's `Cargo.toml` for the auth generator: extra
//! dependencies, their features, and the OAuth and `WebAuthn` config stubs.

use crate::generate::schema_edit::declares_package;

/// Extra Cargo dependencies the auth generator needs on top of the model deps.
pub(super) const AUTH_EXTRA_DEPS: &[(&str, &str)] = &[
    ("axum", "\"0.8\""),
    ("maud", "{ version = \"0.27\", features = [\"axum\"] }"),
    ("sha2", "{ version = \"0.11\", features = [] }"),
    ("hex", "\"0.4\""),
    ("rand", "{ version = \"0.10\", features = [\"sys_rng\"] }"),
    ("tokio", "{ version = \"1\", features = [\"time\"] }"),
    ("tracing", "\"0.1\""),
];

/// Extra Cargo dependencies pulled in only by `--passkeys`.
///
/// - `webauthn-rs` (with `danger-allow-state-serialisation`) provides the
///   `WebAuthn` ceremony implementation. State serialisation lets the in-progress
///   ceremony challenge survive across requests via the session.
/// - `uuid` generates random credential IDs if the authenticator doesn't supply one.
/// - `conditional-ui` gates `start/finish_discoverable_authentication` in webauthn-rs.
pub(super) const PASSKEY_EXTRA_DEPS: &[(&str, &str)] = &[
    (
        "webauthn-rs",
        "{ version = \"0.6\", features = [\"danger-allow-state-serialisation\", \"conditional-ui\"] }",
    ),
    ("uuid", "{ version = \"1\", features = [\"v4\"] }"),
    ("base64", "\"0.23\""),
];

/// The byte index of the first occurrence of `needle` in `s` that falls
/// outside any quoted string. A `#`, `]`, `,`, or similar character inside a
/// quoted TOML value is not syntax at all — Cargo allows unusual feature
/// names (and git-fork path fragments) containing any of these for a
/// path/git dependency — so a raw, quote-blind search risks mistaking part
/// of a value for the comment marker, the array's closing bracket, or an
/// element separator.
pub(super) fn find_unquoted(s: &str, needle: char) -> Option<usize> {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Double,
        Single,
    }
    let mut quote = Quote::None;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match (c, &quote) {
            ('"', Quote::None) => quote = Quote::Double,
            ('\'', Quote::None) => quote = Quote::Single,
            ('"', Quote::Double) | ('\'', Quote::Single) => quote = Quote::None,
            ('\\', Quote::Double) => {
                chars.next(); // skip the escaped character
            }
            (c, Quote::None) if c == needle => return Some(i),
            _ => {}
        }
    }
    None
}

/// The byte index of the first occurrence of the literal substring `needle`
/// in `s` that starts outside any quoted string — the same guard
/// `find_unquoted` gives a single character, extended to a key name like
/// `"features = ["` that could coincidentally appear inside an unrelated
/// quoted path or URL fragment (`path = "../features = [fork"` is valid
/// TOML), which would otherwise anchor every later bracket search to the
/// wrong position inside that quoted value.
pub(super) fn find_unquoted_str(s: &str, needle: &str) -> Option<usize> {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Double,
        Single,
    }
    let mut quote = Quote::None;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if quote == Quote::None && s[i..].starts_with(needle) {
            return Some(i);
        }
        match (c, &quote) {
            ('"', Quote::None) => quote = Quote::Double,
            ('\'', Quote::None) => quote = Quote::Single,
            ('"', Quote::Double) | ('\'', Quote::Single) => quote = Quote::None,
            ('\\', Quote::Double) => {
                chars.next();
            }
            _ => {}
        }
    }
    None
}

/// Splits `s` on `,` characters that fall outside any quoted string, so a
/// quoted feature name containing a literal comma is kept whole rather than
/// torn into two garbage entries.
pub(super) fn split_unquoted_commas(s: &str) -> Vec<&str> {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Double,
        Single,
    }
    let mut quote = Quote::None;
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match (c, &quote) {
            ('"', Quote::None) => quote = Quote::Double,
            ('\'', Quote::None) => quote = Quote::Single,
            ('"', Quote::Double) | ('\'', Quote::Single) => quote = Quote::None,
            ('\\', Quote::Double) => {
                chars.next();
            }
            (',', Quote::None) => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// The code portion of a Cargo.toml line, up to (not including) its first
/// `#` outside any quoted string — the start of a TOML comment. A raw
/// substring/character search over a whole line risks matching text that
/// isn't syntax at all: a feature name mentioned in a comment, a stray
/// `]`/`}` inside one, or (the reverse mistake) a `#` that is itself inside
/// a quoted value rather than starting a comment — a git-fork path/URL
/// fragment like `"../autumn-web#fork"` is valid TOML, not a comment marker.
pub(super) fn strip_line_comment(s: &str) -> &str {
    find_unquoted(s, '#').map_or(s, |i| &s[..i])
}

/// Required features for the `webauthn-rs` dependency.
///
/// `danger-allow-state-serialisation` enables session storage of ceremony state.
/// `conditional-ui` gates `start/finish_discoverable_authentication`.
pub(super) const WEBAUTHN_RS_FEATURES: &[&str] =
    &["danger-allow-state-serialisation", "conditional-ui"];

/// Ensure an existing `webauthn-rs` dependency carries the features the generated
/// routes need.
///
/// `ensure_cargo_dependencies` skips a crate that is already declared, so a project
/// that already lists `webauthn-rs` without `conditional-ui` would scaffold but fail
/// to compile. This merges the missing features into the existing declaration —
/// shorthand, inline-table, or `[dependencies.webauthn-rs]` subtable form.
#[allow(clippy::too_many_lines)]
pub(super) fn ensure_webauthn_rs_features(toml: &str) -> String {
    const CRATE: &str = "webauthn-rs";
    let trailing_newline = toml.ends_with('\n');
    let mut lines: Vec<String> = toml.lines().map(str::to_owned).collect();
    let simple_prefix = format!("{CRATE} = \"");
    let table_prefix = format!("{CRATE} = {{");
    let subtable_header = format!("[dependencies.{CRATE}]");
    let subtable_header_underscore = format!("[dependencies.{}]", CRATE.replace('-', "_"));
    let feats_csv = WEBAUTHN_RS_FEATURES
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ");

    let merge_missing = |line: &str| -> Option<String> {
        let feat_bracket = find_unquoted_str(strip_line_comment(line), "features = [")?;
        let list_start = feat_bracket + "features = [".len();
        let close_off = find_unquoted(&line[list_start..], ']')?;
        let list_end = close_off + list_start;
        let existing_list = &line[list_start..list_end];
        let additions: Vec<String> = WEBAUTHN_RS_FEATURES
            .iter()
            .filter(|f| !existing_list.contains(&format!("\"{f}\"")))
            .map(|f| format!("\"{f}\""))
            .collect();
        if additions.is_empty() {
            return None; // already complete
        }
        let sep = if existing_list.trim().is_empty() || existing_list.trim().ends_with(',') {
            ""
        } else {
            ", "
        };
        Some(format!(
            "{}{sep}{}{}",
            &line[..list_end],
            additions.join(", "),
            &line[list_end..]
        ))
    };

    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim().to_owned();
        let indent: String = lines[i]
            .chars()
            .take_while(char::is_ascii_whitespace)
            .collect();

        if let Some(rest) = trimmed.strip_prefix(&simple_prefix) {
            let version = rest.split('"').next().unwrap_or("0.6");
            lines[i] = format!(
                "{indent}{CRATE} = {{ version = \"{version}\", features = [{feats_csv}] }}"
            );
            break;
        }

        if trimmed.starts_with(&table_prefix) {
            if let Some(new_line) = merge_missing(&trimmed) {
                lines[i] = format!("{indent}{new_line}");
            } else if find_unquoted_str(strip_line_comment(&trimmed), "features = [").is_none() {
                // No `features` key at all — insert one before the closing brace.
                if let Some(close_brace) = trimmed.rfind('}') {
                    let before = trimmed[..close_brace].trim_end();
                    let sep = if before.ends_with('{') { " " } else { ", " };
                    lines[i] = format!("{indent}{before}{sep}features = [{feats_csv}] }}");
                }
            }
            break;
        }

        if trimmed == subtable_header || trimmed == subtable_header_underscore {
            let mut j = i + 1;
            while j < lines.len() && !lines[j].trim().starts_with('[') {
                let t = lines[j].trim().to_owned();
                if t.starts_with("features") {
                    let ind2: String = lines[j]
                        .chars()
                        .take_while(char::is_ascii_whitespace)
                        .collect();
                    if find_unquoted(strip_line_comment(&t), ']').is_some() {
                        // Single-line `features = [...]`.
                        if let Some(new_line) = merge_missing(&t) {
                            lines[j] = format!("{ind2}{new_line}");
                        }
                    } else {
                        // Multiline `features = [` … `]` array: rebuild it on one line with the
                        // missing features appended. Scan only each line's code before `#`, and
                        // only outside quotes: a `]` or `,` in a comment or a quoted feature name
                        // is not an array boundary.
                        let mut close_line = None;
                        let mut k = j;
                        while k < lines.len() {
                            let tk = lines[k].trim();
                            if k > j && tk.starts_with('[') {
                                break; // next table header — array never closed
                            }
                            if find_unquoted(strip_line_comment(&lines[k]), ']').is_some() {
                                close_line = Some(k);
                                break;
                            }
                            k += 1;
                        }
                        if let Some(cl) = close_line {
                            let j_bracket = lines[j].find('[').unwrap_or(lines[j].len());
                            let mut list_text =
                                strip_line_comment(&lines[j][j_bracket + 1..]).to_owned();
                            for line in &lines[j + 1..cl] {
                                list_text.push(' ');
                                list_text.push_str(strip_line_comment(line.trim()));
                            }
                            let cl_close = find_unquoted(strip_line_comment(&lines[cl]), ']')
                                .unwrap_or(lines[cl].len());
                            list_text.push(' ');
                            list_text.push_str(strip_line_comment(&lines[cl][..cl_close]));
                            let trailing = lines[cl]
                                [cl_close.saturating_add(1).min(lines[cl].len())..]
                                .to_owned();

                            let mut entries: Vec<String> = split_unquoted_commas(&list_text)
                                .into_iter()
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                                .map(str::to_owned)
                                .collect();
                            let mut changed = false;
                            for f in WEBAUTHN_RS_FEATURES {
                                let quoted = format!("\"{f}\"");
                                if !entries.iter().any(|e| e == &quoted) {
                                    entries.push(quoted);
                                    changed = true;
                                }
                            }
                            if changed {
                                let rebuilt =
                                    format!("{ind2}features = [{}]{trailing}", entries.join(", "));
                                lines.splice(j..=cl, std::iter::once(rebuilt));
                            }
                        }
                    }
                    let mut out = lines.join("\n");
                    if trailing_newline {
                        out.push('\n');
                    }
                    return out;
                }
                j += 1;
            }
            // No `features` key found in the subtable — insert one.
            lines.insert(i + 1, format!("features = [{feats_csv}]"));
            break;
        }

        i += 1;
    }

    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}

/// Extra Cargo dependencies pulled in only by `--totp`.
///
/// - `totp-rs` (with the `qr` feature) provides RFC 6238 TOTP plus QR rendering.
/// - `aes-gcm` encrypts the TOTP secret at rest.
/// - `base64` encodes the encrypted secret / decodes the encryption key.
///
/// Recovery codes are hashed with bcrypt via the existing `autumn_web::auth`
/// hashing path, so no extra hashing dependency is required.
pub(super) const TOTP_EXTRA_DEPS: &[(&str, &str)] = &[
    (
        "totp-rs",
        "{ version = \"5\", features = [\"qr\", \"gen_secret\", \"otpauth\"] }",
    ),
    ("aes-gcm", "\"0.11\""),
    ("base64", "\"0.23\""),
];

/// `totp-rs` cargo features the generated `--totp` routes rely on
/// (`Secret::generate_secret`, `TOTP::new` with `otpauth`, `get_qr_base64`).
pub(super) const TOTP_RS_FEATURES: &[&str] = &["qr", "gen_secret", "otpauth"];

/// Ensure an existing `totp-rs` dependency carries the features the generated
/// routes need.
///
/// `ensure_cargo_dependencies` skips a crate that is already declared, so an app
/// that already lists `totp-rs` (perhaps without `qr`/`gen_secret`/`otpauth`)
/// would scaffold but fail to compile. This merges the missing features into the
/// existing declaration — shorthand, inline-table, or `[dependencies.totp-rs]`
/// subtable form — mirroring the `autumn-web` feature helpers.
#[allow(clippy::too_many_lines)]
pub(super) fn ensure_totp_rs_features(toml: &str) -> String {
    const CRATE: &str = "totp-rs";
    let trailing_newline = toml.ends_with('\n');
    let mut lines: Vec<String> = toml.lines().map(str::to_owned).collect();
    let simple_prefix = format!("{CRATE} = \"");
    let table_prefix = format!("{CRATE} = {{");
    let subtable_header = format!("[dependencies.{CRATE}]");
    let subtable_header_underscore = format!("[dependencies.{}]", CRATE.replace('-', "_"));
    let feats_csv = TOTP_RS_FEATURES
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ");

    // Merge `TOTP_RS_FEATURES` into the `[ ... ]` list in `line`. Returns `None` when there is no
    // list and `Some(None)` when it is already complete.
    let merge_into_list = |line: &str, bracket_search: &str| -> Option<Option<String>> {
        let feat_bracket = find_unquoted_str(strip_line_comment(line), bracket_search)?;
        let list_start = feat_bracket + bracket_search.len();
        let close_off = find_unquoted(&line[list_start..], ']')?;
        let list_end = close_off + list_start;
        let existing_list = &line[list_start..list_end];
        let additions: Vec<String> = TOTP_RS_FEATURES
            .iter()
            .filter(|f| !existing_list.contains(&format!("\"{f}\"")))
            .map(|f| format!("\"{f}\""))
            .collect();
        if additions.is_empty() {
            return Some(None); // list present and already complete
        }
        let sep = if existing_list.trim().is_empty() || existing_list.trim().ends_with(',') {
            ""
        } else {
            ", "
        };
        Some(Some(format!(
            "{}{sep}{}{}",
            &line[..list_end],
            additions.join(", "),
            &line[list_end..]
        )))
    };

    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim().to_owned();
        let indent: String = lines[i]
            .chars()
            .take_while(char::is_ascii_whitespace)
            .collect();

        // `totp-rs = "5"` → promote to a table carrying the required features.
        if let Some(rest) = trimmed.strip_prefix(&simple_prefix) {
            // Stop at the closing quote so a trailing `# note` stays out of the version string.
            let (version, trailing) = rest.find('"').map_or_else(
                || (rest.trim_end_matches('"'), ""),
                |close| (&rest[..close], rest[close + 1..].trim()),
            );
            let trailing = if trailing.is_empty() {
                String::new()
            } else {
                format!(" {trailing}")
            };
            lines[i] = format!(
                "{indent}{CRATE} = {{ version = \"{version}\", features = [{feats_csv}] }}{trailing}"
            );
            break;
        }

        // `totp-rs = { ... }` inline table → merge any missing features.
        if trimmed.starts_with(&table_prefix) {
            if let Some(result) = merge_into_list(&trimmed, "features = [") {
                match result {
                    Some(new_line) => lines[i] = format!("{indent}{new_line}"),
                    None => return toml.to_owned(),
                }
                break;
            } else if let Some(close_brace) = trimmed.rfind('}') {
                // No `features` key — insert one before the closing brace.
                let before = trimmed[..close_brace].trim_end();
                let sep = if before.ends_with('{') { " " } else { ", " };
                lines[i] = format!("{indent}{before}{sep}features = [{feats_csv}] }}");
                break;
            }
        }

        // `[dependencies.totp-rs]` subtable form → merge into (or add) a
        // `features = [...]` key within the subtable body.
        if trimmed == subtable_header || trimmed == subtable_header_underscore {
            let mut feature_line: Option<usize> = None;
            let mut j = i + 1;
            while j < lines.len() {
                let tj = lines[j].trim();
                if tj.starts_with('[') {
                    break;
                }
                if tj.starts_with("features") && tj.contains('[') {
                    feature_line = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(fl) = feature_line {
                let tj = lines[fl].trim().to_owned();
                let indent_j: String = lines[fl]
                    .chars()
                    .take_while(char::is_ascii_whitespace)
                    .collect();
                if find_unquoted(strip_line_comment(&tj), ']').is_some() {
                    // Single-line `features = [...]`.
                    match merge_into_list(&tj, "[") {
                        Some(Some(new_line)) => lines[fl] = format!("{indent_j}{new_line}"),
                        Some(None) => return toml.to_owned(),
                        None => {}
                    }
                } else {
                    // Multiline `features = [` … `]` array: rebuild it on one line with the missing
                    // features appended. Scan only each line's code before `#`, and only outside
                    // quotes: a `]` or `,` in a comment or a quoted feature name is not an array
                    // boundary.
                    let mut close_line = None;
                    let mut k = fl;
                    while k < lines.len() {
                        let tk = lines[k].trim();
                        if k > fl && tk.starts_with('[') {
                            break; // next table header — array never closed
                        }
                        if find_unquoted(strip_line_comment(&lines[k]), ']').is_some() {
                            close_line = Some(k);
                            break;
                        }
                        k += 1;
                    }
                    if let Some(cl) = close_line {
                        let fl_bracket = lines[fl].find('[').unwrap_or(lines[fl].len());
                        let mut list_text =
                            strip_line_comment(&lines[fl][fl_bracket + 1..]).to_owned();
                        for line in &lines[fl + 1..cl] {
                            list_text.push(' ');
                            list_text.push_str(strip_line_comment(line.trim()));
                        }
                        let cl_close = find_unquoted(strip_line_comment(&lines[cl]), ']')
                            .unwrap_or(lines[cl].len());
                        list_text.push(' ');
                        list_text.push_str(strip_line_comment(&lines[cl][..cl_close]));
                        let trailing =
                            lines[cl][cl_close.saturating_add(1).min(lines[cl].len())..].to_owned();

                        let mut entries: Vec<String> = split_unquoted_commas(&list_text)
                            .into_iter()
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(str::to_owned)
                            .collect();
                        let mut changed = false;
                        for f in TOTP_RS_FEATURES {
                            let q = format!("\"{f}\"");
                            if !entries.iter().any(|e| e == &q) {
                                entries.push(q);
                                changed = true;
                            }
                        }
                        if !changed {
                            return toml.to_owned();
                        }
                        let rebuilt =
                            format!("{indent_j}features = [{}]{trailing}", entries.join(", "));
                        lines.splice(fl..=cl, std::iter::once(rebuilt));
                    }
                }
            } else {
                // No `features` key in the subtable — add one right after the header.
                lines.insert(i + 1, format!("features = [{feats_csv}]"));
            }
            break;
        }
        i += 1;
    }

    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}

/// Ensure `autumn-web` in `[dependencies]` carries `features = ["<feature_name>"]`.
///
/// Handles the three common forms a fresh Autumn project may use:
/// - `autumn-web = "x.y"` (simple string)
/// - `autumn-web = { version = "x.y", ... }` (inline table)
/// - `[dependencies.autumn-web]` subtable (hyphenated spelling, or the
///   underscore-normalized `[dependencies.autumn_web]` spelling — but only when
///   its body renames the package back with `package = "autumn-web"`; without
///   that rename Cargo resolves the table to a different package literally
///   named `autumn_web`, which must be left untouched)
///
/// Shared by the `oauth2`/`mail`/`webauthn` feature injectors below. The only
/// thing that ever varied between those three copies (once #2752/#2771 closed
/// the underscore-subtable soundness gap and #2948/#3084 closed the multiline-
/// array gaps in all three) was which feature string to require — see the
/// clone-class history in issue #2753.
#[allow(clippy::too_many_lines)]
pub(super) fn ensure_autumn_web_feature(toml: &str, feature_name: &str) -> String {
    const CRATE: &str = "autumn-web";
    let feature_lit = format!("\"{feature_name}\"");
    let feature: &str = &feature_lit;

    let mut lines: Vec<String> = toml.lines().map(str::to_owned).collect();
    let trailing_newline = toml.ends_with('\n');

    let simple_prefix = format!("{CRATE} = \"");
    let table_prefix = format!("{CRATE} = {{");
    let subtable_header = format!("[dependencies.{CRATE}]");
    let subtable_header_underscore = format!("[dependencies.{}]", CRATE.replace('-', "_"));

    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim().to_owned();
        let indent: String = lines[i]
            .chars()
            .take_while(char::is_ascii_whitespace)
            .collect();

        if let Some(rest) = trimmed.strip_prefix(&simple_prefix) {
            let version = rest.trim_end_matches('"');
            lines[i] =
                format!("{indent}{CRATE} = {{ version = \"{version}\", features = [{feature}] }}");
            break;
        }

        if trimmed.starts_with(&table_prefix) {
            // Check only the code before `#`: a comment mentioning the feature is not TOML.
            if strip_line_comment(&trimmed).contains(feature) {
                break; // already present
            }
            if let Some(feat_bracket) =
                find_unquoted_str(strip_line_comment(&trimmed), "features = [")
            {
                let list_start = feat_bracket + "features = [".len();
                if let Some(close_bracket) = find_unquoted(&trimmed[list_start..], ']') {
                    let list_end = close_bracket + list_start;
                    let existing = trimmed[list_start..list_end].trim();
                    let new_list = if existing.is_empty() {
                        feature.to_owned()
                    } else {
                        format!("{existing}, {feature}")
                    };
                    lines[i] = format!(
                        "{indent}{}{}{}",
                        &trimmed[..list_start],
                        new_list,
                        &trimmed[list_end..]
                    );
                } else {
                    // Multiline `features = [` … `]` array (legal TOML since 1.0).
                    merge_feature_into_multiline_array(
                        &mut lines,
                        i,
                        &trimmed[list_start..],
                        feature,
                    );
                }
            } else {
                let close = trimmed.rfind('}').unwrap();
                let before_close = trimmed[..close].trim_end();
                let sep = if before_close.ends_with('{') {
                    ""
                } else {
                    ", "
                };
                lines[i] = format!(
                    "{indent}{}{sep}features = [{feature}]{}",
                    &trimmed[..close],
                    &trimmed[close..]
                );
            }
            break;
        }

        // Cargo does not normalize `-`/`_` in a dependency table key: `[dependencies.autumn_web]`
        // names an unrelated package unless its body says `package = "autumn-web"`. Require that
        // before treating the underscore form as a match, as
        // `find_section_start_with_autumn_web_package` does.
        let underscore_aliases_autumn_web = trimmed == subtable_header_underscore && {
            let body_end = lines[i + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with('['))
                .map_or(lines.len(), |p| i + 1 + p);
            lines[i + 1..body_end].iter().any(|l| {
                let code = l.split_once('#').map_or(l.as_str(), |(before, _)| before);
                declares_package(code, CRATE)
            })
        };

        if trimmed == subtable_header || underscore_aliases_autumn_web {
            let mut j = i + 1;
            let mut found_features = false;
            while j < lines.len() {
                let t = lines[j].trim().to_owned();
                if t.starts_with('[') {
                    break;
                }
                if t.starts_with("features") {
                    found_features = true;
                    // Check only the code before `#`: a mention of the feature there is not TOML,
                    // and a `]` there would make a multiline array look single-line.
                    if strip_line_comment(&t).contains(feature) {
                        break;
                    }
                    if let Some(open) = t.find('[') {
                        if let Some(close) = find_unquoted(strip_line_comment(&t), ']') {
                            let inner = t[open + 1..close].trim();
                            let new_inner = if inner.is_empty() {
                                feature.to_owned()
                            } else {
                                format!("{inner}, {feature}")
                            };
                            let indent_j: String = lines[j]
                                .chars()
                                .take_while(char::is_ascii_whitespace)
                                .collect();
                            lines[j] = format!("{indent_j}features = [{new_inner}]");
                        } else {
                            // Multiline `features = [` … `]` array.
                            merge_feature_into_multiline_array(
                                &mut lines,
                                j,
                                &t[open + 1..],
                                feature,
                            );
                        }
                    }
                    break;
                }
                j += 1;
            }
            if !found_features {
                lines.insert(i + 1, format!("features = [{feature}]"));
            }
            break;
        }

        i += 1;
    }

    let mut out = lines.join("\n");
    if trailing_newline && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Merge `feature` into a multiline `features = [` … `]` array whose
/// opening `[` is on `lines[open_idx]`, with `opener_tail` the text already
/// on that same line after the `[`. No-ops if `feature` is already present
/// anywhere in the array. Shared by both the inline-table and subtable forms
/// `ensure_autumn_web_feature` parses — the only difference between those
/// two copies was ever how each one located the opener line's tail text,
/// never the merge logic itself (see the missed-fix history across
/// #2948/#3084, cited at both call sites).
pub(super) fn merge_feature_into_multiline_array(
    lines: &mut [String],
    open_idx: usize,
    opener_tail: &str,
    feature: &str,
) {
    let mut k = open_idx + 1;
    let mut already_present = false;
    let mut close_line = None;
    while k < lines.len() {
        let tk = lines[k].trim();
        if tk.starts_with('[') {
            break;
        }
        let code = strip_line_comment(tk);
        if let Some(close_idx) = find_unquoted(code, ']') {
            // In an inline table more fields can follow the `]` on this line (`], path = "…" }`),
            // so only the text before `]` belongs to the array.
            if code[..close_idx].contains(feature) {
                already_present = true;
            }
            close_line = Some(k);
            break;
        }
        if code.contains(feature) {
            already_present = true;
        }
        k += 1;
    }
    let (true, Some(k)) = (!already_present, close_line) else {
        return;
    };
    let tk = lines[k].trim().to_owned();
    let close_idx = find_unquoted(&tk, ']').unwrap_or(tk.len());
    let before_close = tk[..close_idx].trim();
    // The closing line may hold no entry, so the last entry can be on an earlier line, including
    // the opener's text after `[`.
    let last_entry = (open_idx..=k).rev().find_map(|idx| {
        let raw: &str = if idx == k {
            before_close
        } else if idx == open_idx {
            opener_tail
        } else {
            &lines[idx]
        };
        let raw = strip_line_comment(raw).trim();
        (!raw.is_empty()).then(|| raw.to_owned())
    });
    let sep = if last_entry.is_some_and(|e| !e.ends_with(',')) {
        ", "
    } else {
        ""
    };
    let indent_k: String = lines[k]
        .chars()
        .take_while(char::is_ascii_whitespace)
        .collect();
    lines[k] = format!("{indent_k}{before_close}{sep}{feature}{}", &tk[close_idx..]);
}

/// Ensure `autumn-web` in `[dependencies]` has `features = ["oauth2"]`.
pub(super) fn ensure_autumn_web_oauth2_feature(toml: &str) -> String {
    ensure_autumn_web_feature(toml, "oauth2")
}

/// Ensure `autumn-web` in `[dependencies]` has `features = ["mail"]`.
pub(super) fn ensure_autumn_web_mail_feature(toml: &str) -> String {
    ensure_autumn_web_feature(toml, "mail")
}

pub(super) fn append_oauth_stubs_to_toml(existing: &str, providers: &[String]) -> String {
    let mut out = existing.trim_end().to_owned();
    for name in providers {
        let header = format!("[auth.oauth2.{name}]");
        if out.contains(&header) {
            continue;
        }
        out.push('\n');
        out.push_str(&oauth_provider_stub_block(name));
    }
    out.push('\n');
    out
}

/// The exact `[auth.oauth2.<name>]` stub block [`append_oauth_stubs_to_toml`]
/// inserts for a known or unknown provider name. Shared with
/// `remove_oauth_provider_stubs` (via [`toml_table_block_matches`]) so
/// `autumn destroy` can verify a block is still byte-identical to this stub
/// — never hand-filled with real credentials, and never a pre-existing
/// block `generate` left untouched — before removing it.
pub(super) fn oauth_provider_stub_block(name: &str) -> String {
    match name {
        "github" => r#"[auth.oauth2.github]
client_id = ""
client_secret = ""
authorize_url = "https://github.com/login/oauth/authorize"
token_url = "https://github.com/login/oauth/access_token"
userinfo_url = "https://api.github.com/user"
redirect_uri = "http://localhost:3000/auth/github/callback"
scope = "read:user user:email"
"#
        .to_owned(),
        "google" => r#"[auth.oauth2.google]
client_id = ""
client_secret = ""
authorize_url = "https://accounts.google.com/o/oauth2/v2/auth"
token_url = "https://oauth2.googleapis.com/token"
userinfo_url = "https://openidconnect.googleapis.com/v1/userinfo"
redirect_uri = "http://localhost:3000/auth/google/callback"
scope = "openid profile email"
issuer = "https://accounts.google.com"
jwks_url = "https://www.googleapis.com/oauth2/v3/certs"
discovery_url = "https://accounts.google.com"
"#
        .to_owned(),
        "microsoft" => r#"[auth.oauth2.microsoft]
client_id = ""
client_secret = ""
authorize_url = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
token_url = "https://login.microsoftonline.com/common/oauth2/v2.0/token"
redirect_uri = "http://localhost:3000/auth/microsoft/callback"
scope = "openid profile email"
issuer = "https://login.microsoftonline.com/common/v2.0"
jwks_url = "https://login.microsoftonline.com/common/discovery/v2.0/keys"
discovery_url = "https://login.microsoftonline.com/common/v2.0"
"#
        .to_owned(),
        _ => format!(
            r#"[auth.oauth2.{name}]
client_id = ""
client_secret = ""
authorize_url = "https://example.com/oauth/authorize"
token_url = "https://example.com/oauth/token"
redirect_uri = "http://localhost:3000/auth/{name}/callback"
scope = "openid profile email"
"#
        ),
    }
}

/// Ensure `autumn-web` in `[dependencies]` has `features = ["webauthn"]`.
pub(super) fn ensure_autumn_web_webauthn_feature(toml: &str) -> String {
    ensure_autumn_web_feature(toml, "webauthn")
}

pub(super) fn append_webauthn_stub_to_toml(
    existing: &str,
    rp_id: &str,
    rp_name: &str,
    rp_origin: &str,
) -> String {
    if existing.contains("[auth.webauthn]") {
        return existing.to_owned();
    }
    let mut out = existing.trim_end().to_owned();
    out.push_str("\n\n[auth.webauthn]\n");
    out.push_str("rp_id = \"");
    out.push_str(rp_id);
    out.push_str("\"\nrp_name = \"");
    out.push_str(rp_name);
    out.push_str("\"\nrp_origin = \"");
    out.push_str(rp_origin);
    out.push_str("\"\n");
    out
}

/// Inverse of [`append_oauth_stubs_to_toml`] (`autumn destroy`, issue #1048).
///
/// Removes each `[auth.oauth2.<provider>]` stub block for `providers`, but
/// only when its current content is still byte-identical to the stub
/// `append_oauth_stubs_to_toml` would have inserted — never a block that
/// pre-existed before this `generate` call (real credentials `generate`
/// never touched), and never one the user has since filled in. A no-op for
/// any provider whose header isn't present, or whose content no longer
/// matches (already destroyed, hand-edited, or a pre-existing real config).
pub(in crate::generate) fn remove_oauth_provider_stubs(
    existing: &str,
    providers: &[String],
) -> String {
    let mut content = existing.to_owned();
    for name in providers {
        let header = format!("[auth.oauth2.{name}]");
        if toml_table_block_matches(&content, &header, &oauth_provider_stub_block(name)) {
            content = remove_toml_table_block(&content, &header);
        }
    }
    content
}

/// Inverse of [`append_webauthn_stub_to_toml`] (`autumn destroy`, issue #1048).
///
/// A no-op if `[auth.webauthn]` isn't present, or if its content no longer
/// matches exactly what `append_webauthn_stub_to_toml` always inserts (the
/// same "never touch a pre-existing or since-edited block" guard as
/// [`remove_oauth_provider_stubs`]).
pub(in crate::generate) fn remove_webauthn_stub(existing: &str) -> String {
    const HEADER: &str = "[auth.webauthn]";
    let expected = "[auth.webauthn]\n\
                     rp_id = \"localhost\"\n\
                     rp_name = \"My App\"\n\
                     rp_origin = \"http://localhost:3000\"\n";
    if toml_table_block_matches(existing, HEADER, expected) {
        remove_toml_table_block(existing, HEADER)
    } else {
        existing.to_owned()
    }
}

/// The `(start, end)` line-index span of a top-level `[header]` TOML table —
/// the header line through the last line before the next top-level `[...]`
/// header or EOF. `None` if `header` isn't present.
pub(super) fn toml_table_block_range(lines: &[&str], header: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.trim() == header)?;
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |rel| start + 1 + rel);
    Some((start, end))
}

/// Whether `[header]`'s current block content is byte-identical (ignoring a
/// trailing-newline difference) to `expected_block` — used to verify a stub
/// hasn't been hand-filled with real values, or didn't pre-exist before
/// `generate` ever ran, before `autumn destroy` removes it.
pub(super) fn toml_table_block_matches(existing: &str, header: &str, expected_block: &str) -> bool {
    let lines: Vec<&str> = existing.lines().collect();
    let Some((start, end)) = toml_table_block_range(&lines, header) else {
        return false;
    };
    lines[start..end].join("\n").trim_end() == expected_block.trim_end()
}

/// Remove a top-level `[header]` TOML table — the header line and every line
/// up to (but not including) the next top-level `[...]` header or EOF — plus
/// one immediately preceding blank separator line, if present.
///
/// This is the exact inverse shape of how [`append_oauth_stubs_to_toml`] and
/// [`append_webauthn_stub_to_toml`] insert a table at the end of the file
/// (`existing.trim_end()` followed by a separator and the new block): consuming
/// one preceding blank line here undoes that separator, and discarding
/// everything from the header to EOF when this is the last table in the file
/// undoes the trailing blank line those functions leave behind. A no-op if
/// `header` isn't present.
pub(super) fn remove_toml_table_block(existing: &str, header: &str) -> String {
    let lines: Vec<&str> = existing.lines().collect();
    let Some((start, end)) = toml_table_block_range(&lines, header) else {
        return existing.to_owned();
    };

    let mut block_start = start;
    if block_start > 0 && lines[block_start - 1].trim().is_empty() {
        block_start -= 1;
    }

    let mut new_lines: Vec<&str> = Vec::with_capacity(lines.len());
    new_lines.extend_from_slice(&lines[..block_start]);
    new_lines.extend_from_slice(&lines[end..]);
    let mut out = new_lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}
