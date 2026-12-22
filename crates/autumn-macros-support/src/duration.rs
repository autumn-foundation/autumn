//! The duration spelling macro attributes accept, checked at expansion.
//!
//! `"30s"`, `"5m"`, `"1h 30m"`, `"1d"`: whole numbers, each followed by one
//! of `s`, `m`, `h`, `d`, summed. Spaces between parts are skipped. The total
//! must be greater than zero and fit in a `u64` of seconds.
//!
//! This is the same grammar as `autumn_web::task::parse_duration`, which
//! parses config values at run time. A proc-macro crate cannot call into
//! `autumn-web` (it depends on the macros), so the grammar is written twice.
//! `autumn-cli`'s `duration_grammar_drift` test fails if the two copies
//! accept different strings or give different totals.

/// Parses a duration string into whole seconds.
///
/// # Errors
///
/// Returns a message naming `s` and the reason when it is not a duration.
pub fn parse_duration_secs(s: &str) -> Result<u64, String> {
    let mut total_secs: u64 = 0;
    let mut current = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if ch.is_ascii_alphabetic() {
            let num: u64 = current
                .parse()
                .map_err(|_| format!("invalid duration: '{s}' (expected e.g. \"30s\")"))?;
            current.clear();
            let scale = match ch {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86400,
                _ => return Err(format!("invalid duration: '{s}' (unit must be s/m/h/d)")),
            };
            total_secs = num
                .checked_mul(scale)
                .and_then(|scaled| total_secs.checked_add(scaled))
                .ok_or_else(|| format!("invalid duration: '{s}' (overflow)"))?;
        } else if ch != ' ' {
            return Err(format!("invalid duration: '{s}'"));
        }
    }
    if !current.is_empty() {
        return Err(format!(
            "invalid duration: '{s}' (trailing number without unit)"
        ));
    }
    if total_secs == 0 {
        return Err(format!(
            "invalid duration: '{s}' (must be greater than zero)"
        ));
    }
    Ok(total_secs)
}

#[cfg(test)]
mod tests {
    use super::parse_duration_secs;

    #[test]
    fn sums_each_unit() {
        assert_eq!(parse_duration_secs("1d 1h 1m 1s"), Ok(90_061));
    }

    #[test]
    fn names_the_reason_it_rejects() {
        for (input, reason) in [
            ("5", "trailing number without unit"),
            ("5x", "unit must be s/m/h/d"),
            ("0s", "must be greater than zero"),
            ("307445734561825861m", "overflow"),
            ("m", "expected e.g."),
        ] {
            let err = parse_duration_secs(input).expect_err(input);
            assert!(err.contains(reason), "{input:?}: {err}");
            assert!(err.contains(&format!("'{input}'")), "{input:?}: {err}");
        }
    }
}
