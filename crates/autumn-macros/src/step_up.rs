//! `#[step_up]` proc macro implementation.
//!
//! Generates a step-up authentication guard that runs as a
//! `FromRequestParts` gate — a hidden, handler-unique parameter inserted
//! ahead of the handler's own parameters — instead of a statement inside the
//! handler body (issue #1668). Axum resolves every `FromRequestParts`
//! extractor, left to right, *before* it ever reaches a `FromRequest` body
//! extractor (`Json` / `Form` / `Multipart`) and short-circuits on the first
//! rejection, so a stale/missing step-up session is rejected before the
//! request body is parsed, rather than after.
//!
//! ## Forms
//!
//! - `#[step_up]` -- require fresh auth with the default max-age (5 minutes)
//! - `#[step_up(max_age = "5m")]` -- require fresh auth within 5 minutes
//! - `#[step_up(max_age = "1h")]` -- require fresh auth within 1 hour

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::LitStr;

use crate::idempotency_guard::should_own_replay;

/// Parse the `#[step_up(max_age = "…")]` attribute arguments.
///
/// Returns `Some(seconds)` when `max_age` is specified, `None` for bare
/// `#[step_up]`.
fn parse_step_up_args(attr: TokenStream) -> syn::Result<Option<u64>> {
    if attr.is_empty() {
        return Ok(None);
    }

    let meta: syn::MetaNameValue = syn::parse2(attr)?;
    let key = meta.path.get_ident().map(std::string::ToString::to_string);
    if key.as_deref() != Some("max_age") {
        return Err(syn::Error::new_spanned(
            &meta.path,
            "#[step_up] only accepts a `max_age` argument (e.g. #[step_up(max_age = \"5m\")])",
        ));
    }

    let value_str: LitStr = match &meta.value {
        syn::Expr::Lit(expr_lit) => match &expr_lit.lit {
            syn::Lit::Str(s) => s.clone(),
            _ => {
                return Err(syn::Error::new_spanned(
                    &meta.value,
                    "max_age must be a string literal, e.g. \"5m\"",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                &meta.value,
                "max_age must be a string literal, e.g. \"5m\"",
            ));
        }
    };

    let secs = parse_max_age_str_at_compile_time(&value_str)
        .map_err(|msg| syn::Error::new_spanned(&value_str, msg))?;
    Ok(Some(secs))
}

/// Parse a duration string at macro-expansion time.
///
/// Clone class `step_up::max_age_grammar` (linked, not merged): this
/// function and `autumn_web::step_up::parse_max_age_str` in
/// `crates/autumn-web/src/step_up.rs` parse the same `max_age` grammar,
/// once at macro-expansion time and once at runtime. `autumn-macros` cannot
/// depend on `autumn-web`, so they stay two copies. Both test modules run the
/// same `parse_max_age_grammar_table`: change both copies and both tables
/// together. The multiplications are checked, as in every other duration
/// parser in the workspace since #236.
fn parse_max_age_str_at_compile_time(lit: &LitStr) -> Result<u64, String> {
    let s = lit.value();
    if let Some(mins) = s.strip_suffix('m') {
        return mins
            .parse::<u64>()
            .map_err(|_| format!("invalid max_age: '{s}' (expected e.g. \"5m\")"))?
            .checked_mul(60)
            .ok_or_else(|| format!("invalid max_age: '{s}' (overflow)"));
    }
    if let Some(hours) = s.strip_suffix('h') {
        return hours
            .parse::<u64>()
            .map_err(|_| format!("invalid max_age: '{s}' (expected e.g. \"1h\")"))?
            .checked_mul(3600)
            .ok_or_else(|| format!("invalid max_age: '{s}' (overflow)"));
    }
    if let Some(secs) = s.strip_suffix('s') {
        return secs
            .parse::<u64>()
            .map_err(|_| format!("invalid max_age: '{s}' (expected e.g. \"30s\")"));
    }
    s.parse::<u64>()
        .map_err(|_| format!("invalid max_age: '{s}' (expected seconds or e.g. \"5m\")"))
}

/// Build the runtime freshness-check token stream that runs inside the gate's
/// `from_request_parts`, after the extractor prelude has bound `state`,
/// `__autumn_session`, `__autumn_step_up_headers`, `__autumn_step_up_uri`,
/// `__autumn_step_up_method`, and `__autumn_idempotency_replay`.
fn build_check_call(max_age_tokens: &TokenStream) -> TokenStream {
    quote! {
        const __AUTUMN_STEP_UP_MAX_AGE: ::core::option::Option<u64> = #max_age_tokens;
        // Resolve max_age before the check so the response can advertise the
        // exact value actually enforced (not the compile-time default).
        let __max_age_secs: u64 =
            ::autumn_web::step_up::__resolve_step_up_max_age(state, __AUTUMN_STEP_UP_MAX_AGE);
        if let ::core::result::Result::Err(__autumn_step_up_error) =
            ::autumn_web::step_up::__check_step_up_with_config(
                &__autumn_session,
                state,
                __AUTUMN_STEP_UP_MAX_AGE,
            ).await
        {
            if let ::core::option::Option::Some(__autumn_response) =
                ::autumn_web::idempotency::__replay_finalized_session_response_for_anonymous(
                    &__autumn_session,
                    state.auth_session_key(),
                    &__autumn_idempotency_replay,
                )
                .await
            {
                return ::core::result::Result::Err(__autumn_response);
            }
            let __wants_json: bool = __autumn_step_up_headers
                .get(::autumn_web::reexports::axum::http::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.contains("application/json") || s.contains("+json"))
                .unwrap_or(false);
            if __wants_json {
                return ::core::result::Result::Err(
                    ::autumn_web::step_up::__step_up_json_response(__max_age_secs),
                );
            } else {
                // For non-GET requests: prefer Referer so the user returns to
                // the page with the form after reauth rather than a POST/DELETE
                // endpoint that has no GET handler.
                // For GET requests: use the current URI so the user is sent
                // directly back to the page they were trying to open.
                let __is_mutating = __autumn_step_up_method != ::autumn_web::reexports::axum::http::Method::GET;
                let __return_to: ::std::string::String = if __is_mutating {
                    let __referer_path = __autumn_step_up_headers
                        .get(::autumn_web::reexports::axum::http::header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(::autumn_web::step_up::referer_path);
                    let __path = __referer_path.as_deref().unwrap_or_else(|| {
                        __autumn_step_up_uri
                            .path_and_query()
                            .map(|pq| pq.as_str())
                            .unwrap_or_else(|| __autumn_step_up_uri.path())
                    });
                    ::autumn_web::step_up::encode_return_to(__path)
                } else {
                    ::autumn_web::step_up::encode_return_to(
                        __autumn_step_up_uri
                            .path_and_query()
                            .map(|pq| pq.as_str())
                            .unwrap_or_else(|| __autumn_step_up_uri.path()),
                    )
                };
                return ::core::result::Result::Err(
                    ::autumn_web::reexports::axum::response::IntoResponse::into_response(
                        ::autumn_web::reexports::axum::response::Redirect::to(
                            &::std::format!("/reauth?return_to={__return_to}")
                        )
                    ),
                );
            }
        }
    }
}

/// Expand the `#[step_up]` / `#[step_up(max_age = "Nm")]` attribute.
#[allow(clippy::too_many_lines)]
// `item` is only ever borrowed via
// `param_helpers::split_leading_items_and_reject_incompatible` now, but
// keeps the owned `TokenStream` signature every macro entry point in this
// crate shares (and the proc-macro boundary in `lib.rs` requires).
#[allow(clippy::needless_pass_by_value)]
pub fn step_up_macro(attr: TokenStream, item: TokenStream) -> TokenStream {
    let max_age_opt = match parse_step_up_args(attr) {
        Ok(v) => v,
        Err(err) => return err.to_compile_error(),
    };
    let (leading_items, mut input_fn) =
        match crate::param_helpers::split_leading_items_and_reject_incompatible(&item, "step_up") {
            Ok(v) => v,
            Err(err) => return err,
        };

    // An attribute sharing #[authorize]'s argument grammar under a different
    // name is refused rather than guessed at — see
    // `authorize::reject_if_ambiguous_authorize_shape`'s doc comment.
    if let Some(err) = crate::authorize::reject_if_ambiguous_authorize_shape(&input_fn) {
        return err;
    }

    let max_age_tokens = max_age_opt.map_or_else(
        || quote! { ::core::option::Option::None },
        |n| {
            let lit = proc_macro2::Literal::u64_suffixed(n);
            quote! { ::core::option::Option::Some(#lit) }
        },
    );
    let check_call = build_check_call(&max_age_tokens);
    // Inert copy of `check_call`'s own `__AUTUMN_STEP_UP_MAX_AGE` const,
    // spliced into the handler body below (mirroring `secured_macro`'s
    // `role_scope_consts`/`markers` split): #1668 moved the step-up check
    // itself into the gate below, so `check_call`'s copy of this const never
    // reaches the handler's own body any more, but
    // `api_doc::infer_response_body`'s guard recovery
    // (`RESPONSE_REWRITING_GUARD_MARKERS`) requires exactly this const IN the
    // body to tell a real guard's `__autumn_inner` wrapper apart from
    // unrelated code with the same shape (issue #2516), so
    // `api_doc::recover_guarded_return_type` can still recover the
    // pre-rewrite return type for OpenAPI when #[step_up] expands before the
    // route macro (#1677).
    let max_age_marker = quote! {
        #[allow(dead_code)]
        const __AUTUMN_STEP_UP_MAX_AGE: ::core::option::Option<u64> = #max_age_tokens;
    };
    let fn_name = input_fn.sig.ident.clone();
    let gate_ident = format_ident!("__AutumnStepUpGate_{}", fn_name);

    // Whether THIS gate should also serve a cached idempotency replay: see
    // `should_own_replay` for the full ordering rationale (issue #1668's
    // pre-body gates and `#[authorize]`'s in-body check must never both skip
    // replay-ownership, nor both claim it). Replay is checked BEFORE the
    // step-up freshness check (unchanged from before this gate existed): a
    // cached response for an already-completed mutation needs no fresh
    // step-up to replay, since replaying serves the exact stored bytes rather
    // than re-executing the handler.
    let owns_replay = should_own_replay(&input_fn);
    let replay_check = if owns_replay {
        crate::idempotency_guard::owned_replay_check_tokens()
    } else {
        quote! {
            let __autumn_idempotency_replay = parts
                .extensions
                .get::<::autumn_web::idempotency::IdempotencyReplayResponse>()
                .cloned()
                .map(::autumn_web::reexports::axum::extract::Extension);
        }
    };

    // Both the freshness check and the replay lookup run inside a
    // `FromRequestParts` gate: a hidden parameter inserted ahead of the
    // handler's own parameters, rather than as a statement inside the handler
    // body. Axum resolves every `FromRequestParts` extractor before it ever
    // reaches a `FromRequest` body extractor (`Json` / `Form` / `Multipart`)
    // and short-circuits on the first rejection, so a stale/missing step-up
    // session never causes the body to be parsed.
    let gate_item = crate::request_gate::wrap_gate(
        &gate_ident,
        &quote! {
            // A real `Session` extraction (not a raw extensions
            // lookup) so a missing `SessionLayer` still fails loudly,
            // exactly as the hidden `__autumn_session: Session`
            // handler parameter this replaces did.
            let __autumn_session: ::autumn_web::session::Session = match
                <::autumn_web::session::Session as ::autumn_web::reexports::axum::extract::FromRequestParts<::autumn_web::AppState>>
                    ::from_request_parts(parts, state).await
            {
                ::core::result::Result::Ok(__session) => __session,
                ::core::result::Result::Err(__never) => match __never {},
            };
            let __autumn_step_up_headers = parts.headers.clone();
            let __autumn_step_up_uri = parts.uri.clone();
            let __autumn_step_up_method = parts.method.clone();
            #replay_check
            #check_call
        },
    );

    let original_response =
        crate::param_helpers::build_original_response(&input_fn.block, &input_fn.sig.output);

    // Insert the gate as the FIRST parameter — ahead of every other
    // extractor, including any earlier-inserted guard gate (which then
    // correctly runs AFTER this one; see `should_own_replay`'s doc comment).
    crate::request_gate::insert_gate_param(&mut input_fn, &gate_ident);

    input_fn.block = syn::parse_quote! {
        {
            #max_age_marker
            #original_response
        }
    };

    quote! {
        #leading_items
        #gate_item
        #input_fn
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::step_up_macro;
    use crate::static_route::static_get_macro;

    /// Characterization test (Echo refactor, clone class: the
    /// `FromRequestParts` gate skeleton shared with `secured`/`throttle`):
    /// pins `#[step_up(max_age = "5m")]`'s exact expansion — exercising the
    /// session extraction, the freshness check, and (as the only guard on
    /// this handler) the replay lookup all at once — so that factoring the
    /// gate's struct+impl skeleton into `request_gate::wrap_gate` cannot
    /// silently change a single token of it.
    #[test]
    fn step_up_macro_expansion_is_unchanged_by_the_gate_skeleton_refactor() {
        let generated = step_up_macro(
            quote! { max_age = "5m" },
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert_eq!(
            generated,
            include_str!("../testdata/step_up_golden.txt").trim_end()
        );
    }

    /// Characterization for clone class `step_up::max_age_grammar`:
    /// the same table runs against `autumn_web::step_up::parse_max_age_str`,
    /// the runtime copy. Change a row here, change it there.
    #[test]
    fn parse_max_age_grammar_table() {
        let parse = |s: &str| {
            super::parse_max_age_str_at_compile_time(&syn::LitStr::new(
                s,
                proc_macro2::Span::call_site(),
            ))
        };
        let ok: &[(&str, u64)] = &[
            ("1m", 60),
            ("5m", 300),
            ("0m", 0),
            ("1h", 3_600),
            ("2h", 7_200),
            ("30s", 30),
            ("300", 300),
            ("0", 0),
            ("+5m", 300),
            ("18446744073709551615", u64::MAX),
            ("18446744073709551615s", u64::MAX),
            ("307445734561825860m", 18_446_744_073_709_551_600),
            ("5124095576030431h", 18_446_744_073_709_551_600),
        ];
        for &(input, secs) in ok {
            assert_eq!(parse(input), Ok(secs), "input {input:?}");
        }
        let err: &[(&str, &str)] = &[
            ("", "invalid max_age: '' (expected seconds or e.g. \"5m\")"),
            (
                "5x",
                "invalid max_age: '5x' (expected seconds or e.g. \"5m\")",
            ),
            ("5ms", "invalid max_age: '5ms' (expected e.g. \"30s\")"),
            ("1h30m", "invalid max_age: '1h30m' (expected e.g. \"5m\")"),
            ("-5m", "invalid max_age: '-5m' (expected e.g. \"5m\")"),
            (" 5m", "invalid max_age: ' 5m' (expected e.g. \"5m\")"),
            (
                "5d",
                "invalid max_age: '5d' (expected seconds or e.g. \"5m\")",
            ),
            ("h", "invalid max_age: 'h' (expected e.g. \"1h\")"),
        ];
        for &(input, message) in err {
            assert_eq!(parse(input), Err(message.to_owned()), "input {input:?}");
        }
    }

    #[test]
    fn parse_max_age_rejects_overflow() {
        for input in [
            "307445734561825861m",
            "18446744073709551615m",
            "5124095576030432h",
            "18446744073709551615h",
        ] {
            assert_eq!(
                super::parse_max_age_str_at_compile_time(&syn::LitStr::new(
                    input,
                    proc_macro2::Span::call_site(),
                )),
                Err(format!("invalid max_age: '{input}' (overflow)")),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn step_up_rejects_when_invoked_on_a_static_route_handler_via_an_alias() {
        // See `secured::tests::secured_rejects_when_invoked_on_a_static_route_handler_via_an_alias`
        // for the full rationale (Codex review on #2513, tenth finding).
        let accepted = static_get_macro(
            quote! { "/private" },
            quote! {
                #[auth]
                async fn private() -> &'static str { "private" }
            },
        );
        assert!(
            !accepted.to_string().contains("compile_error"),
            "static_get_macro cannot recognize an aliased guard attribute by name: {accepted}"
        );

        let accepted_fn = crate::param_helpers::extract_fn_item(accepted, "private");
        let generated = step_up_macro(quote! {}, quote! { #accepted_fn }).to_string();

        assert!(
            generated.contains("compile_error"),
            "step_up_macro must reject a handler already marked as a #[static_get] route, \
             regardless of what alias attribute name the source used to invoke it: {generated}"
        );
    }

    #[test]
    fn step_up_bare_generates_check_call() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn delete_account() -> &'static str {
                    "deleted"
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("__check_step_up_with_config"),
            "bare #[step_up] should generate a step-up check:\n{generated}"
        );
    }

    #[test]
    fn step_up_with_max_age_minutes_emits_seconds() {
        let generated = step_up_macro(
            quote! { max_age = "5m" },
            quote! {
                async fn delete_account() -> &'static str {
                    "deleted"
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("__check_step_up_with_config"),
            "should contain step-up check:\n{generated}"
        );
        assert!(
            generated.contains("300u64"),
            "5m should expand to 300u64:\n{generated}"
        );
    }

    #[test]
    fn step_up_with_max_age_hours() {
        let generated = step_up_macro(
            quote! { max_age = "1h" },
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("3600u64"),
            "1h should expand to 3600u64:\n{generated}"
        );
    }

    #[test]
    fn step_up_with_max_age_seconds() {
        let generated = step_up_macro(
            quote! { max_age = "30s" },
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("30u64"),
            "30s should expand to 30u64:\n{generated}"
        );
    }

    #[test]
    fn step_up_injects_session_parameter() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("__autumn_session"),
            "should inject session parameter:\n{generated}"
        );
    }

    #[test]
    fn check_runs_in_a_from_request_parts_gate() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("FromRequestParts"),
            "the check must run in a FromRequestParts gate, not a body statement:\n{generated}"
        );
        assert!(
            generated.contains("struct __AutumnStepUpGate_handler"),
            "should emit a handler-unique gate marker struct:\n{generated}"
        );
        assert!(
            !generated.contains("__autumn_state"),
            "the old hidden State<AppState> handler parameter should be gone — the gate reads \
             state from its own `from_request_parts` argument instead:\n{generated}"
        );
    }

    #[test]
    fn step_up_injects_headers_parameter() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("__autumn_step_up_headers"),
            "should inject headers parameter:\n{generated}"
        );
    }

    #[test]
    fn step_up_injects_uri_parameter() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("__autumn_step_up_uri"),
            "should inject URI parameter:\n{generated}"
        );
    }

    #[test]
    fn step_up_rejects_sync_functions() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                fn sync_handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("compile_error"),
            "should emit compile_error for non-async functions:\n{generated}"
        );
    }

    #[test]
    fn step_up_rejects_unknown_attribute_key() {
        let generated = step_up_macro(
            quote! { unknown_arg = "value" },
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("compile_error"),
            "should emit compile_error for unknown attribute key:\n{generated}"
        );
    }

    #[test]
    fn step_up_generates_redirect_for_html_client() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        // Should redirect to /reauth?return_to=… for non-JSON clients
        assert!(
            generated.contains("/reauth"),
            "should redirect to /reauth for HTML clients:\n{generated}"
        );
    }

    #[test]
    fn step_up_generates_json_response_branch() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        // Should call __step_up_json_response for JSON clients
        assert!(
            generated.contains("__step_up_json_response"),
            "should call JSON response helper for API clients:\n{generated}"
        );
    }

    #[test]
    fn inserts_gate_as_first_parameter_when_stacked_with_secured() {
        // Simulate `#[secured]` having already expanded and inserted its own
        // gate parameter ahead of `#[step_up]`'s. Each gate is now an
        // independent `FromRequestParts` parameter (issue #1668) rather than a
        // shared hidden `Session`/`State` pair, so there is no more
        // duplicate-parameter risk to guard against — but `#[step_up]`'s own
        // gate must still land as the new FIRST parameter, ahead of
        // `#[secured]`'s (which then correctly runs second; see
        // `should_own_replay`'s doc comment).
        let generated_fn = {
            let generated = step_up_macro(
                quote! {},
                quote! {
                    async fn handler(_g: __AutumnSecuredGate_handler) -> &'static str { "ok" }
                },
            );
            let items: syn::File = syn::parse2(generated).expect("generated tokens must parse");
            items
                .items
                .into_iter()
                .find_map(|item| match item {
                    syn::Item::Fn(f) if f.sig.ident == "handler" => Some(f),
                    _ => None,
                })
                .expect("handler fn must be present in the expansion")
        };
        let first_param = generated_fn
            .sig
            .inputs
            .first()
            .expect("handler must have at least the gate parameter");
        let syn::FnArg::Typed(pat_type) = first_param else {
            panic!("first parameter must be a typed gate parameter");
        };
        let syn::Type::Path(type_path) = pat_type.ty.as_ref() else {
            panic!("gate parameter must be a named type");
        };
        assert_eq!(
            type_path.path.segments.last().unwrap().ident,
            "__AutumnStepUpGate_handler",
            "the newly-inserted gate must be the FIRST parameter"
        );
    }

    #[test]
    fn defers_replay_when_authorize_still_pending() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                #[authorize("update", resource = Post)]
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            !generated.contains("__replay_response"),
            "must defer replay-ownership while #[authorize] is still pending:\n{generated}"
        );
    }

    #[test]
    fn owns_replay_when_unguarded() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("__replay_response"),
            "an otherwise-unguarded step-up handler's gate must own replay-serving:\n{generated}"
        );
    }

    #[test]
    fn defers_replay_to_an_earlier_gate_when_stacked() {
        // Simulate `#[secured]` having already expanded and inserted its own
        // gate parameter ahead of `#[step_up]`'s.
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler(_g: __AutumnSecuredGate_handler) -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            !generated.contains("__replay_response"),
            "must defer replay-ownership to the earlier-inserted gate:\n{generated}"
        );
    }

    #[test]
    fn step_up_injects_method_parameter() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("__autumn_step_up_method"),
            "should inject method parameter for GET/POST distinction:\n{generated}"
        );
    }

    #[test]
    fn step_up_uses_resolve_max_age_for_json_response() {
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> &'static str { "ok" }
            },
        )
        .to_string();
        assert!(
            generated.contains("__resolve_step_up_max_age"),
            "should call __resolve_step_up_max_age so WWW-Authenticate max-age \
             reflects the actual configured value:\n{generated}"
        );
    }

    #[test]
    fn step_up_handles_nested_impl_trait_return_type() {
        // Rust rejects `impl Trait` in local variable type annotations.
        // A handler returning `Result<impl IntoResponse, _>` or
        // `AutumnResult<impl IntoResponse>` must not produce
        // `let __autumn_inner: Result<impl IntoResponse, _> = …`.
        let generated = step_up_macro(
            quote! {},
            quote! {
                async fn handler() -> Result<impl IntoResponse, String> {
                    Ok("ok")
                }
            },
        )
        .to_string();
        // The generated code must NOT contain the explicit local-type annotation
        // when the return type contains impl Trait.
        assert!(
            !generated.contains("__autumn_inner :"),
            "should not emit an explicit local annotation for nested impl Trait: {generated}"
        );
    }
}
