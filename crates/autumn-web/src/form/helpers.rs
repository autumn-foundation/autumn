//! Internal helpers.

use std::collections::HashMap;

// ── Internal helpers ───────────────────────────────────────────────

pub fn validation_errors_to_map(
    errors: &validator::ValidationErrors,
) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    collect_errors(errors, "", &mut map, &|_, _| None);
    map
}

/// Like [`validation_errors_to_map`], but `resolve` gets a chance to supply a
/// message for a field and code before the hardcoded English fallback runs.
///
/// `resolve` is consulted only when a `validator::ValidationError` has no
/// explicit `.message` — an explicit message always wins.
pub fn validation_errors_to_map_with(
    errors: &validator::ValidationErrors,
    resolve: &dyn Fn(&str, &str) -> Option<String>,
) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    collect_errors(errors, "", &mut map, resolve);
    map
}

pub(super) fn collect_errors(
    errors: &validator::ValidationErrors,
    prefix: &str,
    map: &mut HashMap<String, Vec<String>>,
    resolve: &dyn Fn(&str, &str) -> Option<String>,
) {
    for (field, kind) in errors.errors() {
        let key = if prefix.is_empty() {
            (*field).to_string()
        } else {
            format!("{prefix}.{field}")
        };
        match kind {
            validator::ValidationErrorsKind::Field(errs) => {
                let messages: Vec<String> = errs
                    .iter()
                    .map(|e| {
                        e.message.as_ref().map_or_else(
                            || {
                                resolve(&key, &e.code)
                                    .unwrap_or_else(|| format!("validation failed: {}", e.code))
                            },
                            ToString::to_string,
                        )
                    })
                    .collect();
                map.entry(key).or_default().extend(messages);
            }
            validator::ValidationErrorsKind::Struct(nested) => {
                collect_errors(nested, &key, map, resolve);
            }
            validator::ValidationErrorsKind::List(list) => {
                for (idx, nested) in list {
                    let indexed_key = format!("{key}[{idx}]");
                    collect_errors(nested, &indexed_key, map, resolve);
                }
            }
        }
    }
}
