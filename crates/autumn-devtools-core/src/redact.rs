//! Scrubbing values before they leave the server (invariant I3).
//!
//! **I3.** Every value under a filtered key leaves the process as
//! [`FILTERED`]; every other value, every key and the order of the pairs are
//! unchanged; and redacting twice gives the same result as redacting once.
//!
//! Which keys are filtered is the caller's decision: `autumn-web` passes the
//! same `ParameterFilter` the dev error overlay and the logs use, so the three
//! surfaces scrub the same keys. `verification/devtools_redact.rs` proves I3
//! for [`redact_pairs`]; the proptests below check both functions.

/// What a filtered value becomes. The same text the logs and the error
/// overlay use.
pub const FILTERED: &str = "[FILTERED]";

/// Replace the value of every pair whose key `is_filtered` accepts.
#[must_use]
pub fn redact_pairs(
    pairs: &[(String, String)],
    is_filtered: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| {
            let value = if is_filtered(key) {
                FILTERED.to_owned()
            } else {
                value.clone()
            };
            (key.clone(), value)
        })
        .collect()
}

/// Scrub the query string of a request target such as `/login?token=abc`.
///
/// The path is kept. Each `key=value` pair whose percent-decoded key
/// `is_filtered` accepts gets [`FILTERED`] as its value. Other pairs, bare
/// keys, the separators and the order are kept byte for byte, so an
/// unfiltered URL comes back unchanged.
#[must_use]
pub fn redact_query(target: &str, is_filtered: impl Fn(&str) -> bool) -> String {
    let Some((path, query)) = target.split_once('?') else {
        return target.to_owned();
    };
    let mut out = String::with_capacity(target.len());
    out.push_str(path);
    out.push('?');
    for (i, pair) in query.split('&').enumerate() {
        if i > 0 {
            out.push('&');
        }
        match pair.split_once('=') {
            Some((key, _)) if is_filtered(&decode_component(key)) => {
                out.push_str(key);
                out.push('=');
                out.push_str(FILTERED);
            }
            _ => out.push_str(pair),
        }
    }
    out
}

/// Percent-decode one `application/x-www-form-urlencoded` component, lossily.
///
/// Used only to match a key against the filter, so a key spelled
/// `pass%77ord` is still caught. A malformed escape is kept as written.
fn decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let hex = bytes
                    .get(i + 1)
                    .and_then(|h| hex_value(*h))
                    .zip(bytes.get(i + 2).and_then(|l| hex_value(*l)));
                if let Some((high, low)) = hex {
                    out.push(high << 4 | low);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn secret(key: &str) -> bool {
        matches!(key, "token" | "password")
    }

    #[test]
    fn redact_query_scrubs_filtered_keys_only() {
        assert_eq!(
            redact_query("/login?user=ann&token=abc&x", secret),
            "/login?user=ann&token=[FILTERED]&x"
        );
    }

    #[test]
    fn redact_query_matches_a_percent_encoded_key() {
        assert_eq!(
            redact_query("/p?pass%77ord=hunter2", secret),
            "/p?pass%77ord=[FILTERED]"
        );
    }

    #[test]
    fn redact_query_keeps_a_url_without_a_query() {
        assert_eq!(redact_query("/posts/42", secret), "/posts/42");
        assert_eq!(redact_query("/posts?", secret), "/posts?");
    }

    #[test]
    fn redact_query_keeps_a_bare_filtered_key() {
        // No value, nothing to leak.
        assert_eq!(redact_query("/p?token", secret), "/p?token");
    }

    #[test]
    fn decode_component_keeps_a_malformed_escape() {
        assert_eq!(decode_component("a%2"), "a%2");
        assert_eq!(decode_component("a%zz+b"), "a%zz b");
        assert_eq!(decode_component("%41"), "A");
    }

    fn arb_pairs() -> impl Strategy<Value = Vec<(String, String)>> {
        prop::collection::vec(
            (
                prop_oneof![
                    Just("token".to_owned()),
                    Just("user".to_owned()),
                    "[a-z]{1,6}"
                ],
                ".{0,8}",
            ),
            0..8,
        )
    }

    proptest! {
        /// I3 for pairs: filtered values become FILTERED, everything else is
        /// untouched, and the function is idempotent.
        #[test]
        fn i3_redact_pairs(pairs in arb_pairs()) {
            let once = redact_pairs(&pairs, secret);
            prop_assert_eq!(once.len(), pairs.len());
            for ((k0, v0), (k1, v1)) in pairs.iter().zip(&once) {
                prop_assert_eq!(k0, k1);
                if secret(k0) {
                    prop_assert_eq!(v1, FILTERED);
                } else {
                    prop_assert_eq!(v0, v1);
                }
            }
            prop_assert_eq!(redact_pairs(&once, secret), once);
        }

        /// I3 for URLs: no filtered value survives, unfiltered URLs are
        /// unchanged, and the function is idempotent.
        #[test]
        fn i3_redact_query(pairs in arb_pairs(), path in "/[a-z/]{0,8}") {
            let query: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{k}={}", v.replace(['&', '#', '?'], "")))
                .collect();
            let target = format!("{path}?{}", query.join("&"));
            let once = redact_query(&target, secret);
            let back = once.split_once('?').map_or("", |(_, q)| q);
            for pair in back.split('&').filter(|p| !p.is_empty()) {
                if let Some((k, v)) = pair.split_once('=') && secret(k) {
                    prop_assert_eq!(v, FILTERED);
                }
            }
            if !pairs.iter().any(|(k, _)| secret(k)) {
                prop_assert_eq!(&once, &target);
            }
            prop_assert_eq!(redact_query(&once, secret), once);
        }
    }
}
