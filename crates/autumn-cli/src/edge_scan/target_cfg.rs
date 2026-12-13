//! Match a `[target.'cfg(...)'.dependencies]` key against the
//! wasm32-wasip1 edge-capsule target.

/// A `cfg(...)` predicate this scan can resolve against the fixed
/// wasm32-wasip1 edge-capsule target: built only from `target_arch = "wasm32"`
/// leaves, combined with `not`, `all`, and `any` — see
/// [`target_key_matches_edge_capsule`].
///
/// [`target_key_matches_edge_capsule`]: super::resolve::target_key_matches_edge_capsule
pub(super) enum TargetCfgPredicate {
    /// A `key = "value"` leaf this scan recognizes, already compared against
    /// wasm32-wasip1's own known value for that key.
    Leaf(bool),
    Not(Box<Self>),
    All(Vec<Self>),
    Any(Vec<Self>),
}

/// wasm32-wasip1's own value(s) for every `key = "value"` shaped `cfg(...)`
/// key this scan resolves — every such pair `rustc --print cfg --target
/// wasm32-wasip1` prints, `debug_assertions` (a bare flag with no value,
/// handled as its own always-true special case in
/// [`TargetCfgPredicate`]'s `Parse` impl instead — see round 25 there)
/// aside — verified directly against that complete output (Codex review on
/// #2739, rounds 14 through 17, each
/// extending the previous round's grammar after a real predicate it did not
/// recognize was found to evaluate as "does not match" when it actually
/// does — the exact dangerous-direction mistake this evaluator exists to
/// avoid: a route Cargo really compiles for the capsule was scanned out).
/// `panic = "abort"` (round 17) is not a target-architecture property like
/// the rest, but it is still a real, always-true cfg for this target —
/// wasm32-wasip1 always builds with `panic = "abort"` — so it belongs here
/// on the same footing. A `cfg(...)` key can list MULTIPLE
/// simultaneous values for one target — `target_has_atomic` does here — and
/// a real predicate checks *membership* in that set: `cfg(target_has_atomic
/// = "32")` is satisfied because "32" is one of five values this target
/// reports for that key, not because it is the only one. Round 15 treated a
/// multi-valued key as entirely unresolvable instead of checking
/// membership, which is why this list holds one entry per `(key, value)`
/// PAIR, not one entry per key — a key with several real values simply
/// appears several times.
///
/// Deliberately excludes `target_feature`: unlike every key here, Cargo's
/// OWN `[target.'cfg(...)'.dependencies]` evaluator does not resolve
/// `target_feature` against a target's real values at all — it is handled
/// as its own special case in [`TargetCfgPredicate`]'s `Parse` impl instead,
/// always false regardless of value or target (verified directly: a real
/// `[target.'cfg(target_feature = "crt-static")'.dependencies]` table pulls
/// in nothing for `--target wasm32-wasip1` even though rustc reports
/// `crt-static` as a real default feature there — Codex review on #2739,
/// round 23, P1).
pub(super) const WASM32_WASIP1_CFG_VALUES: &[(&str, &str)] = &[
    ("target_arch", "wasm32"),
    ("target_os", "wasi"),
    ("target_family", "wasm"),
    ("target_env", "p1"),
    ("target_pointer_width", "32"),
    ("target_vendor", "unknown"),
    ("target_endian", "little"),
    ("target_abi", ""),
    ("target_has_atomic", "8"),
    ("target_has_atomic", "16"),
    ("target_has_atomic", "32"),
    ("target_has_atomic", "64"),
    ("target_has_atomic", "ptr"),
    ("panic", "abort"),
];

impl syn::parse::Parse for TargetCfgPredicate {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        // `parse_any`, because `syn::Ident`'s `Parse` rejects the keywords `true` and `false`.
        let ident: syn::Ident = syn::ext::IdentExt::parse_any(input)?;
        // `cfg(true)`/`cfg(false)` are Cargo's constant predicates: a `cfg(true)` target table
        // applies to every target, wasm32-wasip1 included.
        if ident == "true" || ident == "false" {
            return Ok(Self::Leaf(ident == "true"));
        }
        // Cargo's target-table evaluator treats every `target_feature = "..."` leaf as false,
        // whatever the value: `cfg(target_feature = "crt-static")` pulls in nothing for
        // wasm32-wasip1 and its `not(...)` always applies, although rustc reports `crt-static` for
        // that target. Source-level `#[cfg(target_feature = "...")]` does resolve it.
        if ident == "target_feature" && input.peek(syn::Token![=]) {
            input.parse::<syn::Token![=]>()?;
            let _lit: syn::LitStr = input.parse()?;
            return Ok(Self::Leaf(false));
        }
        let key_is_known = WASM32_WASIP1_CFG_VALUES.iter().any(|(key, _)| ident == key);
        if key_is_known {
            if input.peek(syn::Token![=]) {
                input.parse::<syn::Token![=]>()?;
                let lit: syn::LitStr = input.parse()?;
                let value = lit.value();
                let matches = WASM32_WASIP1_CFG_VALUES
                    .iter()
                    .any(|(key, known_value)| ident == key && value == *known_value);
                return Ok(Self::Leaf(matches));
            }
            // A known key with no `= "value"` (bare `target_has_atomic`) is always false:
            // rustc emits these keys only as `key = "value"` pairs. A leaf, not a parse error,
            // keeps an enclosing `not(...)` resolvable.
            return Ok(Self::Leaf(false));
        }
        if ident == "not" {
            let content;
            syn::parenthesized!(content in input);
            let inner: Self = content.parse()?;
            return Ok(Self::Not(Box::new(inner)));
        }
        if ident == "all" || ident == "any" {
            let content;
            syn::parenthesized!(content in input);
            let list =
                syn::punctuated::Punctuated::<Self, syn::Token![,]>::parse_terminated(&content)?;
            let parts: Vec<Self> = list.into_iter().collect();
            return Ok(if ident == "all" {
                Self::All(parts)
            } else {
                Self::Any(parts)
            });
        }
        // `windows` and `unix` are aliases for `target_family = "..."`. wasm32-wasip1's only family
        // is "wasm", so both are false and `not(windows)` resolves true.
        if ident == "windows" || ident == "unix" {
            return Ok(Self::Leaf(false));
        }
        // Cargo resolves a target table's `debug_assertions` from its fixed per-target cfg set,
        // where it is always true, not from the profile: a
        // `[target.'cfg(debug_assertions)'.dependencies]` entry is built into a `--release` capsule
        // too. The profile's `-C debug-assertions` affects only the crate's own source-level cfg.
        if ident == "debug_assertions" {
            return Ok(Self::Leaf(true));
        }
        // Cargo treats any other bare flag as absent, so it is false rather than a parse error:
        // `cfg(not(my_custom_flag))` includes the dependency, `cfg(my_custom_flag)` does not. An
        // error would fail the whole enclosing predicate.
        if !input.peek(syn::Token![=]) {
            return Ok(Self::Leaf(false));
        }
        // An unknown `key = "value"` is false for the same reason. Consume the value so the
        // enclosing `not`/`all`/`any` still parses.
        input.parse::<syn::Token![=]>()?;
        input.parse::<syn::LitStr>()?;
        Ok(Self::Leaf(false))
    }
}

impl TargetCfgPredicate {
    pub(super) fn eval(&self) -> bool {
        match self {
            Self::Leaf(matches) => *matches,
            Self::Not(inner) => !inner.eval(),
            Self::All(parts) => parts.iter().all(Self::eval),
            Self::Any(parts) => parts.iter().any(Self::eval),
        }
    }
}
