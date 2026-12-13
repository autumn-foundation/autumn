#[cfg(feature = "maud")]
use super::basic_inputs::{
    checkbox_input, number_input, required_number_input, required_text_input,
};
use super::changeset::Changeset;
use super::changeset_form::ChangesetForm;
#[cfg(feature = "maud")]
use super::datetime::{date_input, datetime_input, required_datetime_input};
use super::datetime::{
    deserialize_datetime_local_local, deserialize_datetime_local_local_option,
    deserialize_datetime_local_utc, deserialize_datetime_local_utc_option,
    deserialize_naive_datetime_local, deserialize_naive_datetime_local_option, server_time_zone,
};
use super::decode::from_urlencoded;
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::form_for::form_for;
use super::form_for::{FieldControl, FormField, FormModel};
use super::into_changeset::IntoChangeset;
#[cfg(feature = "maud")]
use super::native_inputs::{aria_live_region, skip_link};
use super::nul_bytes::NUL_CHARACTER_FIELD_ERROR;
#[cfg(feature = "maud")]
use super::rich_text::{
    RichTextLabels, required_rich_text_area, required_rich_text_area_htmx,
    required_rich_text_area_htmx_with_labels,
    required_rich_text_area_htmx_with_token_field_with_labels, required_rich_text_area_with_labels,
    rich_text_area, rich_text_area_htmx, rich_text_area_htmx_with_labels,
    rich_text_area_htmx_with_token_field, rich_text_area_htmx_with_token_field_with_labels,
    rich_text_area_with, rich_text_area_with_labels,
};
#[cfg(feature = "maud")]
use super::select::{required_select_input, select_input};
#[cfg(feature = "maud")]
use super::tags::method_input;
#[cfg(feature = "maud")]
use super::tags::{fast_escape, form_tag};
use super::text_inputs::field_from_urlencoded;
#[cfg(feature = "maud")]
use super::text_inputs::{
    password_input, required_text_input_htmx, required_text_input_htmx_with_token_field,
    submit_button, text_input, text_input_htmx, text_input_htmx_with_token_field, text_input_with,
    textarea_input, textarea_input_with,
};

use super::*;

// ── fast_escape ─────────────────────────────────────────────────

#[test]
fn fast_escape_no_special_chars_borrows() {
    let input = "ART-1042";
    match fast_escape(input) {
        std::borrow::Cow::Borrowed(s) => assert_eq!(s, input),
        std::borrow::Cow::Owned(_) => panic!("expected a borrow, no allocation needed"),
    }
}

#[test]
fn fast_escape_empty_string_borrows() {
    assert!(matches!(fast_escape(""), std::borrow::Cow::Borrowed("")));
}

#[test]
fn fast_escape_escapes_all_four_chars() {
    assert_eq!(fast_escape(r#"&<>""#), "&amp;&lt;&gt;&quot;");
}

#[test]
fn fast_escape_leading_trailing_and_adjacent_specials() {
    assert_eq!(fast_escape("&start"), "&amp;start");
    assert_eq!(fast_escape("end&"), "end&amp;");
    assert_eq!(fast_escape("a&&b"), "a&amp;&amp;b");
    assert_eq!(
        fast_escape("<script>alert('x')</script>"),
        "&lt;script&gt;alert('x')&lt;/script&gt;"
    );
}

#[test]
fn fast_escape_preserves_multibyte_utf8() {
    assert_eq!(fast_escape("café <3"), "café &lt;3");
    assert_eq!(fast_escape("日本語"), "日本語");
}

/// Naive per-byte reference matching `maud::escape::escape_to_string`'s
/// documented behavior verbatim (that module is private to the `maud`
/// crate, so it can't be called directly from here). `fast_escape` is
/// checked against this obviously-correct-by-inspection reference
/// rather than against its own bulk-copy logic.
fn naive_escape_reference(input: &str) -> String {
    // Works on bytes, as `maud` does: casting a UTF-8 lead or continuation byte to `char`
    // would re-encode it as a different multi-byte sequence.
    let mut out = Vec::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'&' => out.extend_from_slice(b"&amp;"),
            b'<' => out.extend_from_slice(b"&lt;"),
            b'>' => out.extend_from_slice(b"&gt;"),
            b'"' => out.extend_from_slice(b"&quot;"),
            _ => out.push(b),
        }
    }
    String::from_utf8(out).expect("escaping ASCII-only replacements preserves valid UTF-8")
}

proptest::proptest! {
    /// `fast_escape` must be byte-for-byte identical to the naive
    /// reference for arbitrary input, including strings that mix the
    /// four special ASCII bytes with arbitrary (possibly multi-byte)
    /// Unicode text.
    #[test]
    fn fast_escape_matches_naive_reference(s in ".*") {
        proptest::prop_assert_eq!(fast_escape(&s).into_owned(), naive_escape_reference(&s));
    }
}

// ── Repeated keys (issue #3394) ────────────────────────────────

mod repeated_keys {
    use super::super::*;
    use std::collections::HashSet;

    #[derive(Debug, serde::Deserialize)]
    struct Numbers {
        #[serde(default)]
        a: Vec<u32>,
    }

    #[test]
    fn repeated_key_decodes_into_vec() {
        let form: Numbers = from_urlencoded(b"a=1&a=2").unwrap();
        assert_eq!(form.a, vec![1, 2]);
    }

    #[test]
    fn no_key_decodes_into_empty_vec() {
        let form: Numbers = from_urlencoded(b"").unwrap();
        assert!(form.a.is_empty());
    }

    #[test]
    fn single_key_decodes_into_one_element_vec() {
        let form: Numbers = from_urlencoded(b"a=7").unwrap();
        assert_eq!(form.a, vec![7]);
    }

    #[test]
    fn repeated_key_decodes_into_hash_set() {
        #[derive(serde::Deserialize)]
        struct Tags {
            #[serde(default)]
            tag: HashSet<String>,
        }
        let form: Tags = from_urlencoded(b"tag=a&tag=b&tag=a").unwrap();
        assert_eq!(form.tag, HashSet::from(["a".to_owned(), "b".to_owned()]));
    }

    #[test]
    fn option_vec_is_none_when_absent_and_some_when_present() {
        #[derive(serde::Deserialize)]
        struct F {
            ids: Option<Vec<i64>>,
        }
        let absent: F = from_urlencoded(b"").unwrap();
        assert_eq!(absent.ids, None);
        let one: F = from_urlencoded(b"ids=3").unwrap();
        assert_eq!(one.ids, Some(vec![3]));
        let two: F = from_urlencoded(b"ids=3&ids=4").unwrap();
        assert_eq!(two.ids, Some(vec![3, 4]));
    }

    #[test]
    fn percent_encoded_values_decode_into_vec() {
        #[derive(serde::Deserialize)]
        struct F {
            #[serde(default)]
            q: Vec<String>,
        }
        let form: F = from_urlencoded(b"q=a%20b&q=c+d&q=%26%3D&q=%C3%A9").unwrap();
        assert_eq!(form.q, vec!["a b", "c d", "&=", "é"]);
    }

    #[test]
    fn repeated_key_into_scalar_is_a_repeated_field_error() {
        #[derive(Debug, serde::Deserialize)]
        struct F {
            #[allow(dead_code)]
            name: String,
        }
        let err = from_urlencoded::<F>(b"name=a&name=b").unwrap_err();
        assert!(err.is_repeated_field(), "{err}");
        assert_eq!(err.field(), Some("name"));
        assert_eq!(err.status(), http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(err.to_string().contains("`name`"), "{err}");
    }

    #[test]
    fn repeated_blank_and_filled_scalar_is_still_repeated() {
        // The blank-drop retry must not remove `count=` and accept `5`.
        #[derive(Debug, serde::Deserialize)]
        struct F {
            #[allow(dead_code)]
            count: Option<i32>,
        }
        let err = from_urlencoded::<F>(b"count=&count=5").unwrap_err();
        assert!(err.is_repeated_field(), "{err}");
    }

    #[test]
    fn malformed_element_is_a_400_not_a_repeat() {
        let err = from_urlencoded::<Numbers>(b"a=1&a=x").unwrap_err();
        assert!(!err.is_repeated_field(), "{err}");
        assert_eq!(err.status(), http::StatusCode::BAD_REQUEST);
        assert_eq!(err.field(), Some("a"));
    }

    #[test]
    fn blank_element_of_a_typed_vec_is_dropped() {
        let form: Numbers = from_urlencoded(b"a=&a=2&a=").unwrap();
        assert_eq!(form.a, vec![2]);
    }

    #[test]
    fn blank_element_of_a_string_vec_is_kept() {
        #[derive(serde::Deserialize)]
        struct F {
            #[serde(default)]
            q: Vec<String>,
        }
        let form: F = from_urlencoded(b"q=&q=x").unwrap();
        assert_eq!(form.q, vec!["", "x"]);
    }

    #[test]
    fn repeated_field_error_bounds_a_hostile_key() {
        let key = format!("k{}\u{7}", "x".repeat(500));
        let body = format!("{key}=1&{key}=2");
        let err = from_urlencoded::<std::collections::HashMap<String, String>>(body.as_bytes())
            .unwrap_err();
        assert!(err.is_repeated_field(), "{err}");
        let text = err.to_string();
        assert!(text.len() < 300, "{text}");
        assert!(!text.contains('\u{7}'), "{text}");
    }

    #[test]
    fn single_value_fields_decode_as_before() {
        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct F {
            name: String,
            age: Option<i32>,
            note: Option<String>,
            #[serde(default)]
            active: bool,
        }
        let form: F = from_urlencoded(b"name=Ann&age=&note=&active=true").unwrap();
        assert_eq!(
            form,
            F {
                name: "Ann".to_owned(),
                age: None,
                note: Some(String::new()),
                active: true,
            }
        );
    }

    #[test]
    fn repeated_field_error_converts_to_a_422_autumn_error() {
        #[derive(Debug, serde::Deserialize)]
        struct F {
            #[allow(dead_code)]
            name: String,
        }
        let err: crate::AutumnError = from_urlencoded::<F>(b"name=a&name=b").unwrap_err().into();
        assert_eq!(err.status(), http::StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn many_blank_elements_decode_in_one_retry() {
        // Each retry drops every blank pair of one key; one retry per pair would cost one full
        // decode per blank (quadratic).
        let mut body = "ids=&".repeat(50_000);
        body.push_str("ids=1");
        let started = std::time::Instant::now();
        let form: Numbers = from_urlencoded(body.replace("ids", "a").as_bytes()).unwrap();
        assert_eq!(form.a, vec![1]);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn invalid_body_converts_to_a_400_autumn_error() {
        let err: crate::AutumnError = from_urlencoded::<Numbers>(b"a=x").unwrap_err().into();
        assert_eq!(err.status(), http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn brackets_are_part_of_the_key_unless_aliased() {
        #[derive(serde::Deserialize)]
        struct Plain {
            #[serde(default)]
            ids: Vec<i64>,
        }
        #[derive(Debug, serde::Deserialize)]
        struct Aliased {
            #[serde(default, alias = "ids[]")]
            ids: Vec<i64>,
        }
        let plain: Plain = from_urlencoded(b"ids[]=1").unwrap();
        assert!(plain.ids.is_empty());
        let aliased: Aliased = from_urlencoded(b"ids[]=1&ids[]=2").unwrap();
        assert_eq!(aliased.ids, vec![1, 2]);
        let mixed = from_urlencoded::<Aliased>(b"ids=1&ids[]=2").unwrap_err();
        assert_eq!(mixed.status(), http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn bool_accepts_on() {
        #[derive(serde::Deserialize)]
        struct F {
            #[serde(default)]
            active: bool,
        }
        let form: F = from_urlencoded(b"active=on").unwrap();
        assert!(form.active);
    }

    #[test]
    fn form_file_accessors_and_debug_hide_the_bytes() {
        let file = FormFile::new(
            "avatar",
            "me.png",
            Some("image/png".to_owned()),
            b"secret".to_vec(),
        );
        assert_eq!(file.field(), "avatar");
        assert_eq!(file.file_name(), "me.png");
        assert_eq!(file.content_type(), Some("image/png"));
        assert_eq!(file.sniffed_content_type(), None);
        assert_eq!(file.len(), 6);
        assert!(!file.is_empty());
        let debug = format!("{file:?}");
        assert!(debug.contains("len: 6"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");
        assert_eq!(file.into_bytes(), b"secret");
    }

    #[test]
    fn with_files_attaches_files_to_a_form() {
        #[derive(serde::Serialize)]
        struct F {
            name: String,
        }
        let mut form = ChangesetForm::without_csrf(F {
            name: "x".to_owned(),
        })
        .with_files(vec![FormFile::new("a", "a.txt", None, Vec::new())]);
        assert!(form.file("a").is_some_and(FormFile::is_empty));
        assert_eq!(form.take_files().len(), 1);
        assert!(form.file("a").is_none());
    }

    #[test]
    fn field_values_lists_every_element_of_a_sequence_field() {
        #[derive(serde::Serialize)]
        struct F {
            tags: Vec<String>,
            ids: Vec<i64>,
            name: String,
        }
        let cs = Changeset::new(F {
            tags: vec!["a".to_owned(), "b".to_owned()],
            ids: vec![1, 2],
            name: "x".to_owned(),
        });
        assert_eq!(cs.field_values("tags"), vec!["a", "b"]);
        assert_eq!(cs.field_values("ids"), vec!["1", "2"]);
        assert_eq!(cs.field_values("name"), vec!["x"]);
        assert!(cs.field_values("missing").is_empty());
    }

    #[test]
    fn field_values_of_a_none_field_is_empty() {
        #[derive(serde::Serialize)]
        struct G {
            tags: Option<Vec<String>>,
        }
        assert!(
            Changeset::new(G { tags: None })
                .field_values("tags")
                .is_empty()
        );
    }

    proptest::proptest! {
        /// Encode a `Vec<String>` as repeated keys, then decode it.
        #[test]
        fn vec_of_strings_round_trips(
            values in proptest::collection::vec(proptest::prelude::any::<String>(), 0..8)
        ) {
            #[derive(serde::Deserialize)]
            struct F {
                #[serde(default)]
                v: Vec<String>,
            }
            let body = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(values.iter().map(|value| ("v", value.as_str())))
                .finish();
            let form: F = from_urlencoded(body.as_bytes()).unwrap();
            proptest::prop_assert_eq!(form.v, values);
        }
    }
}

// ── Changeset::new ─────────────────────────────────────────────

#[test]
fn new_changeset_is_valid() {
    let cs = Changeset::new(42_i32);
    assert!(cs.is_valid());
}

#[test]
fn new_changeset_has_no_errors() {
    let cs = Changeset::new("hello");
    assert!(cs.errors().is_empty());
}

#[test]
fn new_changeset_into_inner() {
    let cs = Changeset::new(99_u8);
    assert_eq!(cs.into_inner(), 99);
}

#[test]
fn new_changeset_data_ref() {
    let cs = Changeset::new(vec![1, 2, 3]);
    assert_eq!(cs.data(), &vec![1, 2, 3]);
}

// ── Changeset::from_errors ─────────────────────────────────────

#[test]
fn from_errors_changeset_is_invalid() {
    let mut errors = HashMap::new();
    errors.insert("name".to_string(), vec!["too short".to_string()]);
    let cs = Changeset::from_errors("data", errors);
    assert!(!cs.is_valid());
}

#[test]
fn from_errors_returns_correct_field_errors() {
    let mut errors = HashMap::new();
    errors.insert("email".to_string(), vec!["invalid email".to_string()]);
    let cs = Changeset::from_errors("data", errors);
    assert_eq!(cs.errors_for("email"), &["invalid email"]);
}

#[test]
fn errors_for_unknown_field_returns_empty_slice() {
    let cs = Changeset::new("data");
    assert!(cs.errors_for("nonexistent").is_empty());
}

#[test]
fn from_errors_multiple_messages_per_field() {
    let mut errors = HashMap::new();
    errors.insert(
        "password".to_string(),
        vec!["too short".to_string(), "must contain a digit".to_string()],
    );
    let cs = Changeset::from_errors("data", errors);
    let msgs = cs.errors_for("password");
    assert_eq!(msgs.len(), 2);
    assert!(msgs.contains(&"too short".to_string()));
    assert!(msgs.contains(&"must contain a digit".to_string()));
}

// ── Changeset::into_valid ──────────────────────────────────────

#[test]
fn into_valid_returns_ok_when_valid() {
    let cs = Changeset::new(42_i32);
    assert_eq!(cs.into_valid().unwrap(), 42);
}

#[test]
fn into_valid_returns_err_when_invalid() {
    let mut errors = HashMap::new();
    errors.insert("x".to_string(), vec!["err".to_string()]);
    let cs = Changeset::from_errors(42_i32, errors);
    assert!(cs.into_valid().is_err());
}

#[test]
fn into_valid_err_preserves_changeset() {
    let mut errors = HashMap::new();
    errors.insert("name".to_string(), vec!["required".to_string()]);
    let cs = Changeset::from_errors(7_i32, errors);
    let err_cs = cs.into_valid().unwrap_err();
    assert_eq!(err_cs.into_inner(), 7);
}

// ── Changeset::field_value ─────────────────────────────────────

#[test]
fn field_value_returns_string_field() {
    #[derive(serde::Serialize)]
    struct Form {
        name: String,
    }
    let cs = Changeset::new(Form {
        name: "Alice".into(),
    });
    assert_eq!(cs.field_value("name"), Some("Alice".to_string()));
}

#[test]
fn field_value_returns_number_as_string() {
    #[derive(serde::Serialize)]
    struct Form {
        age: u32,
    }
    let cs = Changeset::new(Form { age: 30 });
    assert_eq!(cs.field_value("age"), Some("30".to_string()));
}

#[test]
fn field_value_returns_bool_as_string() {
    #[derive(serde::Serialize)]
    struct Form {
        active: bool,
    }
    let cs = Changeset::new(Form { active: true });
    assert_eq!(cs.field_value("active"), Some("true".to_string()));
}

#[test]
fn field_value_returns_none_for_missing_field() {
    #[derive(serde::Serialize)]
    struct Form {
        name: String,
    }
    let cs = Changeset::new(Form {
        name: "Alice".into(),
    });
    assert_eq!(cs.field_value("email"), None);
}

#[test]
fn field_value_after_errors_uses_submitted_data() {
    #[derive(serde::Serialize)]
    struct Form {
        name: String,
    }
    let mut errors = HashMap::new();
    errors.insert("name".to_string(), vec!["too short".to_string()]);
    let cs = Changeset::from_errors(Form { name: "ab".into() }, errors);
    assert_eq!(cs.field_value("name"), Some("ab".to_string()));
}

// ── IntoChangeset ──────────────────────────────────────────────

#[test]
fn into_changeset_valid_input_produces_no_errors() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 3))]
        name: String,
    }
    let cs = F {
        name: "Alice".into(),
    }
    .into_changeset();
    assert!(cs.is_valid());
    assert!(cs.errors_for("name").is_empty());
}

#[test]
fn into_changeset_invalid_input_populates_errors() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 5))]
        name: String,
    }
    let cs = F { name: "ab".into() }.into_changeset();
    assert!(!cs.is_valid());
    assert!(!cs.errors_for("name").is_empty());
}

#[test]
fn into_changeset_with_resolves_a_translated_message_for_an_unmessaged_code() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(email)]
        email: String,
    }
    let cs = F {
        email: "not-an-email".into(),
    }
    .into_changeset_with(|field, code| {
        if field == "email" && code == "email" {
            Some("not a valid address".to_string())
        } else {
            None
        }
    });
    assert!(!cs.is_valid());
    assert_eq!(cs.errors_for("email"), ["not a valid address".to_string()]);
}

#[test]
fn into_changeset_with_falls_back_to_the_default_message_when_resolve_returns_none() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(email)]
        email: String,
    }
    let without_resolver = F {
        email: "not-an-email".into(),
    }
    .into_changeset();
    let with_noop_resolver = F {
        email: "not-an-email".into(),
    }
    .into_changeset_with(|_, _| None);
    assert_eq!(
        with_noop_resolver.errors_for("email"),
        without_resolver.errors_for("email")
    );
}

#[test]
fn into_changeset_with_never_overrides_an_explicit_message() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 5, message = "too short"))]
        name: String,
    }
    let cs = F { name: "ab".into() }.into_changeset_with(|_, _| {
        Some("the resolver's message, which must never win".to_string())
    });
    assert_eq!(cs.errors_for("name"), ["too short".to_string()]);
}

#[test]
fn into_changeset_preserves_data_on_failure() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 5))]
        name: String,
    }
    let cs = F { name: "ab".into() }.into_changeset();
    assert_eq!(cs.data().name, "ab");
}

#[test]
fn into_changeset_multiple_fields_errors() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 3))]
        name: String,
        #[validate(email)]
        email: String,
    }
    let cs = F {
        name: "a".into(),
        email: "not-email".into(),
    }
    .into_changeset();
    assert!(!cs.is_valid());
    assert!(!cs.errors_for("name").is_empty());
    assert!(!cs.errors_for("email").is_empty());
}

mod nested_validation {
    use super::*;
    use validator::Validate as _;

    #[derive(validator::Validate)]
    struct NestedAddress {
        #[validate(length(min = 3, message = "street too short"))]
        street: String,
    }

    #[derive(validator::Validate)]
    struct PersonWithAddress {
        #[validate(nested)]
        address: NestedAddress,
    }

    #[test]
    fn nested_struct_errors_are_flattened_with_dot_notation() {
        let cs = PersonWithAddress {
            address: NestedAddress { street: "x".into() },
        }
        .into_changeset();
        assert!(!cs.is_valid());
        assert!(!cs.errors_for("address.street").is_empty());
    }

    #[derive(validator::Validate)]
    struct NestedContact {
        #[validate(email)]
        email: String,
    }

    #[derive(validator::Validate)]
    struct PersonWithContact {
        #[validate(nested)]
        contact: NestedContact,
    }

    #[test]
    fn into_changeset_with_resolver_sees_the_dotted_nested_key() {
        use std::cell::RefCell;

        let seen_keys: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let cs = PersonWithContact {
            contact: NestedContact {
                email: "not-an-email".into(),
            },
        }
        .into_changeset_with(|field, code| {
            seen_keys.borrow_mut().push(field.to_string());
            (field == "contact.email" && code == "email").then(|| "not a valid address".to_string())
        });
        assert!(!cs.is_valid());
        assert_eq!(
            cs.errors_for("contact.email"),
            ["not a valid address".to_string()]
        );
        // The resolver received the fully dotted key, not the bare field name.
        assert_eq!(seen_keys.into_inner(), vec!["contact.email".to_string()]);
    }
}

// ── ChangesetForm helpers ──────────────────────────────────────

#[test]
fn changeset_form_blank_is_valid() {
    #[derive(validator::Validate, serde::Serialize)]
    struct F {
        #[validate(length(min = 1))]
        name: String,
    }
    let form = ChangesetForm::blank(F { name: "ok".into() }, "tok");
    assert!(form.is_valid()); // via Deref
    assert_eq!(form.csrf_token(), Some("tok"));
}

#[test]
fn changeset_form_deref_exposes_changeset_methods() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 3))]
        name: String,
    }
    let changeset = F { name: "ab".into() }.into_changeset();
    let form = ChangesetForm {
        changeset,
        csrf_token: None,
        csrf_field: "_csrf".into(),
        files: None,
    };
    assert!(!form.is_valid());
    assert!(!form.errors_for("name").is_empty());
}

#[test]
fn changeset_form_into_valid_ok() {
    #[derive(validator::Validate)]
    struct F {
        #[validate(length(min = 1))]
        name: String,
    }
    let form = ChangesetForm {
        changeset: F { name: "ok".into() }.into_changeset(),
        csrf_token: None,
        csrf_field: "_csrf".into(),
        files: None,
    };
    assert!(form.into_valid().is_ok());
}

#[test]
fn changeset_form_into_valid_err_preserves_csrf() {
    #[derive(Debug, validator::Validate)]
    struct F {
        #[validate(length(min = 5))]
        name: String,
    }
    let form = ChangesetForm {
        changeset: F { name: "ab".into() }.into_changeset(),
        csrf_token: Some("tok123".into()),
        csrf_field: "_csrf".into(),
        files: None,
    };
    let err_form = form.into_valid().unwrap_err();
    assert_eq!(err_form.csrf_token(), Some("tok123"));
}

// ── Maud helpers ───────────────────────────────────────────────

#[cfg(feature = "maud")]
#[test]
fn form_tag_renders_action_and_method() {
    let html = form_tag("/users", "post", None, maud::html! { "" }).into_string();
    assert!(html.contains(r#"action="/users""#), "{html}");
    assert!(html.contains(r#"method="post""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_tag_emits_csrf_hidden_input_when_token_provided() {
    let html = form_tag("/users", "post", Some("tok123"), maud::html! { "" }).into_string();
    assert!(html.contains(r#"name="_csrf""#), "{html}");
    assert!(html.contains(r#"value="tok123""#), "{html}");
    assert!(html.contains(r#"type="hidden""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_tag_omits_csrf_input_when_none() {
    let html = form_tag("/users", "post", None, maud::html! { "" }).into_string();
    assert!(!html.contains("_csrf"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_tag_includes_content() {
    let html = form_tag("/x", "post", None, maud::html! { span { "inner" } }).into_string();
    assert!(html.contains("inner"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_tag_emits_method_override_for_delete() {
    let html = form_tag("/posts/42", "delete", None, maud::html! { "" }).into_string();
    // Browser-facing method must be POST so native form submission works.
    assert!(html.contains(r#"method="post""#), "{html}");
    assert!(!html.contains(r#"method="delete""#), "{html}");
    // Hidden override field tells the autumn middleware to rewrite to DELETE.
    assert!(html.contains(r#"name="_method""#), "{html}");
    assert!(html.contains(r#"value="DELETE""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_tag_emits_method_override_for_put_and_patch() {
    let put_html = form_tag("/p/1", "put", None, maud::html! { "" }).into_string();
    assert!(put_html.contains(r#"method="post""#));
    assert!(put_html.contains(r#"value="PUT""#));

    let patch_html = form_tag("/p/1", "PATCH", None, maud::html! { "" }).into_string();
    assert!(patch_html.contains(r#"method="post""#));
    assert!(patch_html.contains(r#"value="PATCH""#));
}

#[cfg(feature = "maud")]
#[test]
fn form_tag_no_override_for_get_or_post() {
    let get_html = form_tag("/p", "get", None, maud::html! { "" }).into_string();
    assert!(!get_html.contains("_method"), "{get_html}");
    let post_html = form_tag("/p", "post", None, maud::html! { "" }).into_string();
    assert!(!post_html.contains("_method"), "{post_html}");
}

#[cfg(feature = "maud")]
#[test]
fn method_input_emits_hidden_field_for_mutating_methods() {
    for method in ["PUT", "PATCH", "DELETE", "delete"] {
        let html = method_input(method).into_string();
        assert!(html.contains(r#"name="_method""#), "{html}");
        assert!(html.contains(r#"type="hidden""#), "{html}");
    }
}

#[cfg(feature = "maud")]
#[test]
fn method_input_writes_the_field_the_override_layer_reads() {
    assert_eq!(
        autumn_ui::links::METHOD_OVERRIDE_FIELD,
        crate::middleware::DEFAULT_METHOD_OVERRIDE_FIELD
    );
}

#[test]
fn method_input_is_empty_for_safe_or_unknown_methods() {
    assert_eq!(method_input("GET").into_string(), "");
    assert_eq!(method_input("POST").into_string(), "");
    assert_eq!(method_input("BREW").into_string(), "");
}

#[cfg(feature = "maud")]
#[test]
fn changeset_form_form_tag_injects_stored_csrf() {
    #[derive(validator::Validate, serde::Serialize)]
    struct F {
        name: String,
    }
    let form = ChangesetForm::blank(
        F {
            name: String::new(),
        },
        "secret-token",
    );
    let html = form
        .form_tag("/x", "post", maud::html! { "" })
        .into_string();
    assert!(html.contains(r#"value="secret-token""#), "{html}");
    assert!(html.contains(r#"name="_csrf""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn changeset_form_form_tag_honours_custom_csrf_field_name() {
    #[derive(validator::Validate, serde::Serialize)]
    struct F {
        name: String,
    }
    let form = ChangesetForm {
        changeset: Changeset::new(F {
            name: String::new(),
        }),
        csrf_token: Some("tok".into()),
        csrf_field: "authenticity_token".into(),
        files: None,
    };
    let html = form
        .form_tag("/x", "post", maud::html! { "" })
        .into_string();
    assert!(html.contains(r#"name="authenticity_token""#), "{html}");
    assert!(!html.contains(r#"name="_csrf""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_renders_label_name_and_value() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = text_input(&cs, "name", "Full Name").into_string();
    assert!(html.contains(r#"name="name""#), "{html}");
    assert!(html.contains(r#"value="Alice""#), "{html}");
    assert!(html.contains("Full Name"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_aria_invalid_false_when_no_errors() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = text_input(&cs, "name", "Name").into_string();
    assert!(html.contains(r#"aria-invalid="false""#), "{html}");
    assert!(!html.contains(r#"role="alert""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_aria_invalid_true_and_error_block_on_failure() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let mut errors = HashMap::new();
    errors.insert("name".to_string(), vec!["too short".to_string()]);
    let cs = Changeset::from_errors(F { name: "ab".into() }, errors);
    let html = text_input(&cs, "name", "Name").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("too short"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_error_block_has_describedby_link() {
    #[derive(serde::Serialize)]
    struct F {
        email: String,
    }
    let mut errors = HashMap::new();
    errors.insert("email".to_string(), vec!["invalid".to_string()]);
    let cs = Changeset::from_errors(F { email: "x".into() }, errors);
    let html = text_input(&cs, "email", "Email").into_string();
    assert!(html.contains("email-error"), "{html}");
    assert!(html.contains(r#"aria-describedby="email-error""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_multiple_errors_all_rendered() {
    #[derive(serde::Serialize)]
    struct F {
        password: String,
    }
    let mut errors = HashMap::new();
    errors.insert(
        "password".to_string(),
        vec!["too short".to_string(), "needs digit".to_string()],
    );
    let cs = Changeset::from_errors(
        F {
            password: "x".into(),
        },
        errors,
    );
    let html = text_input(&cs, "password", "Password").into_string();
    assert!(html.contains("too short"), "{html}");
    assert!(html.contains("needs digit"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn submit_button_renders_button_with_label() {
    let html = submit_button("Save").into_string();
    assert!(html.contains(r#"type="submit""#), "{html}");
    assert!(html.contains("Save"), "{html}");
}

// ── Accessible form helpers ───────────────────────────────

#[cfg(feature = "maud")]
#[test]
fn password_input_renders_type_password() {
    #[derive(serde::Serialize)]
    struct F {
        password: String,
    }
    let cs = Changeset::new(F {
        password: String::new(),
    });
    let html = password_input(&cs, "password", "Password").into_string();
    assert!(html.contains(r#"type="password""#), "{html}");
    assert!(html.contains(r#"name="password""#), "{html}");
    assert!(html.contains("Password"), "{html}");
    // Must NOT expose the value in the rendered HTML
    assert!(!html.contains(r#"value=""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn password_input_emits_aria_invalid_on_error() {
    #[derive(serde::Serialize)]
    struct F {
        password: String,
    }
    let mut errors = HashMap::new();
    errors.insert("password".to_string(), vec!["too short".to_string()]);
    let cs = Changeset::from_errors(
        F {
            password: "x".into(),
        },
        errors,
    );
    let html = password_input(&cs, "password", "Password").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("too short"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn textarea_input_renders_textarea_element() {
    #[derive(serde::Serialize)]
    struct F {
        bio: String,
    }
    let cs = Changeset::new(F {
        bio: "Hello world".into(),
    });
    let html = textarea_input(&cs, "bio", "Bio").into_string();
    assert!(html.contains("<textarea"), "{html}");
    assert!(html.contains(r#"name="bio""#), "{html}");
    assert!(html.contains(r#"id="bio""#), "{html}");
    assert!(html.contains("Bio"), "{html}");
    assert!(html.contains("Hello world"), "{html}");
}

/// Issue #3406: `auto_grow` adds the class to a textarea only.
#[cfg(feature = "maud")]
#[test]
fn auto_grow_marks_a_textarea_and_no_other_control() {
    #[derive(serde::Serialize)]
    struct F {
        bio: String,
        name: String,
    }
    let cs = Changeset::new(F {
        bio: "Hi".into(),
        name: "Ada".into(),
    });
    let grow = FieldOptions::new().auto_grow();
    assert!(grow.is_auto_grow());
    assert!(!FieldOptions::new().is_auto_grow());

    let html = textarea_input_with(&cs, "bio", "Bio", &grow).into_string();
    assert!(
        html.contains(r#"class="autumn-field__input autumn-auto-grow" aria-invalid="false""#),
        "{html}"
    );
    let plain = textarea_input(&cs, "bio", "Bio").into_string();
    assert!(!plain.contains("autumn-auto-grow"), "{plain}");
    let text = text_input_with(&cs, "name", "Name", &grow).into_string();
    assert!(!text.contains("autumn-auto-grow"), "{text}");
}

/// Issue #3406: an invalid auto-grow textarea keeps both classes.
#[cfg(feature = "maud")]
#[test]
fn auto_grow_keeps_the_invalid_class() {
    #[derive(serde::Serialize)]
    struct F {
        bio: String,
    }
    let mut cs = Changeset::new(F { bio: String::new() });
    cs.add_error("bio", "Too short");
    let html =
        textarea_input_with(&cs, "bio", "Bio", &FieldOptions::new().auto_grow()).into_string();
    assert!(
            html.contains(
                r#"class="autumn-field__input autumn-field__input--invalid autumn-auto-grow" aria-invalid="true""#
            ),
            "{html}"
        );
}

/// Issue #3406: the rich-text editor is a textarea too.
#[cfg(feature = "maud")]
#[test]
fn auto_grow_reaches_the_rich_text_editor() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: "# Hi".into(),
    });
    let html = rich_text_area_with(
        &cs,
        "body",
        "Body",
        &RichTextLabels::new(),
        &FieldOptions::new().auto_grow(),
    )
    .into_string();
    assert!(
        html.contains(r#"class="autumn-field__input autumn-rich-text__editor autumn-auto-grow""#),
        "{html}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn textarea_input_aria_invalid_on_error() {
    #[derive(serde::Serialize)]
    struct F {
        bio: String,
    }
    let mut errors = HashMap::new();
    errors.insert("bio".to_string(), vec!["required".to_string()]);
    let cs = Changeset::from_errors(F { bio: String::new() }, errors);
    let html = textarea_input(&cs, "bio", "Bio").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("required"), "{html}");
}

// ── Rich text (issue #1255) ────────────────────────────────────────────

#[test]
fn strict_form_decode_fails_on_a_partially_filled_form() {
    // Why `field_from_urlencoded` exists: a live preview `hx-include`s the whole form, so on a
    // fresh page the other fields are empty and a whole-form decode fails on the first
    // strictly-typed one.
    #[derive(serde::Deserialize)]
    struct PostForm {
        #[allow(dead_code)]
        body: String,
        #[allow(dead_code)]
        count: i64,
    }
    let partial = b"body=hello+%2A%2Aworld%2A%2A&count=";
    assert!(
        serde_urlencoded::from_bytes::<PostForm>(partial).is_err(),
        "whole-form decode must fail here — that is the bug being fixed"
    );
    assert_eq!(
        field_from_urlencoded(partial, "body").as_deref(),
        Some("hello **world**")
    );
}

#[test]
fn field_from_urlencoded_decodes_percent_and_plus_escapes() {
    let body = b"title=hi&body=a+%2B+b+%26+%3Cc%3E&other=x";
    assert_eq!(
        field_from_urlencoded(body, "body").as_deref(),
        Some("a + b & <c>")
    );
    assert_eq!(field_from_urlencoded(body, "title").as_deref(), Some("hi"));
    assert_eq!(field_from_urlencoded(body, "absent"), None);
}

#[test]
fn field_from_urlencoded_handles_empty_and_repeated_keys() {
    // Present but blank, not absent: a cleared editor previews as empty.
    assert_eq!(
        field_from_urlencoded(b"body=&x=1", "body").as_deref(),
        Some("")
    );
    // First occurrence wins: this helper is lenient on purpose.
    assert_eq!(
        field_from_urlencoded(b"body=first&body=second", "body").as_deref(),
        Some("first")
    );
    assert_eq!(field_from_urlencoded(b"", "body"), None);
    // A key that merely *contains* the name must not match.
    assert_eq!(field_from_urlencoded(b"body_extra=no", "body"), None);
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_with_labels_overrides_the_hint() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().hint("Se admite Markdown.");
    let html = rich_text_area_with_labels(&cs, "body", "Body", &labels).into_string();
    assert!(html.contains("Se admite Markdown."), "{html}");
    assert!(!html.contains("Markdown supported"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_with_labels_overrides_the_toolbar_group_label() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().toolbar_group("Formato Markdown");
    let html = rich_text_area_with_labels(&cs, "body", "Body", &labels).into_string();
    assert!(html.contains(r#"aria-label="Formato Markdown""#), "{html}");
    assert!(!html.contains("Markdown formatting"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_with_labels_overrides_the_controls() {
    const CUSTOM_CONTROLS: &[(&str, &str)] = &[("Negrita", "**negrita**")];

    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().controls(CUSTOM_CONTROLS);
    let html = rich_text_area_with_labels(&cs, "body", "Body", &labels).into_string();
    assert!(html.contains("Negrita"), "{html}");
    assert!(html.contains("**negrita**"), "{html}");
    // The default English control names are replaced, not augmented.
    assert!(!html.contains(">Bold<"), "{html}");
    assert!(!html.contains("**bold**"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_htmx_with_labels_overrides_the_preview_heading() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().preview_heading("Vista previa");
    let html = rich_text_area_htmx_with_labels(&cs, "body", "Body", "/p", &labels).into_string();
    assert!(html.contains("Vista previa"), "{html}");
    assert!(!html.contains(">Preview<"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_htmx_with_token_field_with_labels_overrides_the_preview_heading() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().preview_heading("Vista previa");
    let html = rich_text_area_htmx_with_token_field_with_labels(
        &cs,
        "body",
        "Body",
        "/p",
        "_one_time",
        &labels,
    )
    .into_string();
    assert!(html.contains("Vista previa"), "{html}");
    assert!(html.contains(r#"hx-params="not _one_time""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_rich_text_area_with_labels_keeps_the_required_signal_and_labels() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().hint("Se admite Markdown.");
    let html = required_rich_text_area_with_labels(&cs, "body", "Body", &labels).into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("Se admite Markdown."), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_rich_text_area_htmx_with_labels_keeps_the_required_signal_and_labels() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().preview_heading("Vista previa");
    let html =
        required_rich_text_area_htmx_with_labels(&cs, "body", "Body", "/p", &labels).into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("Vista previa"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_rich_text_area_htmx_with_token_field_with_labels_keeps_the_required_signal_and_labels()
{
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let labels = RichTextLabels::new().preview_heading("Vista previa");
    let html = required_rich_text_area_htmx_with_token_field_with_labels(
        &cs,
        "body",
        "Body",
        "/p",
        "_one_time",
        &labels,
    )
    .into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("Vista previa"), "{html}");
    assert!(html.contains(r#"hx-params="not _one_time""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_with_labels_default_labels_match_rich_text_area() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: "Hello **world**".into(),
    });
    assert_eq!(
        rich_text_area_with_labels(&cs, "body", "Body", &RichTextLabels::new()).into_string(),
        rich_text_area(&cs, "body", "Body").into_string()
    );
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_htmx_with_labels_default_labels_match_rich_text_area_htmx() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F { body: "hi".into() });
    assert_eq!(
        rich_text_area_htmx_with_labels(&cs, "body", "Body", "/p", &RichTextLabels::new())
            .into_string(),
        rich_text_area_htmx(&cs, "body", "Body", "/p").into_string()
    );
}

#[cfg(feature = "maud")]
#[test]
fn changeset_form_exposes_the_rich_text_labels_helpers() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let form = ChangesetForm {
        changeset: Changeset::new(F { body: "hi".into() }),
        csrf_token: None,
        csrf_field: "_csrf".to_owned(),
        files: None,
    };
    let labels = RichTextLabels::new().hint("Se admite Markdown.");
    assert_eq!(
        form.rich_text_area_with_labels("body", "Body", &labels)
            .into_string(),
        rich_text_area_with_labels(&form.changeset, "body", "Body", &labels).into_string()
    );
    assert_eq!(
        form.rich_text_area_htmx_with_labels("body", "Body", "/p", &labels)
            .into_string(),
        rich_text_area_htmx_with_labels(&form.changeset, "body", "Body", "/p", &labels)
            .into_string()
    );
    assert_eq!(
        form.rich_text_area_htmx_with_token_field_with_labels(
            "body",
            "Body",
            "/p",
            "_one_time",
            &labels
        )
        .into_string(),
        rich_text_area_htmx_with_token_field_with_labels(
            &form.changeset,
            "body",
            "Body",
            "/p",
            "_one_time",
            &labels
        )
        .into_string()
    );
}

#[cfg(feature = "maud")]
#[test]
fn required_rich_text_area_signals_a_required_field() {
    // Both `String` and a `TEXT NOT NULL` column accept `""`, so without a required signal an
    // empty editor would save a blank body.
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let html = required_rich_text_area(&cs, "body", "Body").into_string();
    assert!(html.contains("required"), "{html}");
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("<textarea"), "{html}");
    assert!(html.contains("autumn-rich-text"), "{html}");

    // A nullable column may be left blank.
    let optional = rich_text_area(&cs, "body", "Body").into_string();
    assert!(!optional.contains(r#"aria-required="true""#), "{optional}");
}

#[cfg(feature = "maud")]
#[test]
fn required_rich_text_area_htmx_keeps_both_the_preview_and_the_signal() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let html =
        required_rich_text_area_htmx(&cs, "body", "Body", "/posts/preview/body").into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains(r#"hx-post="/posts/preview/body""#), "{html}");
    assert!(html.contains(r##"hx-target="#body-preview""##), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_renders_a_labeled_markdown_editor() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: "Hello **world**".into(),
    });
    let html = rich_text_area(&cs, "body", "Body").into_string();
    assert!(html.contains("<textarea"), "{html}");
    assert!(html.contains(r#"name="body""#), "{html}");
    assert!(html.contains(r#"id="body""#), "{html}");
    assert!(html.contains(r#"<label for="body""#), "{html}");
    assert!(html.contains("Body"), "{html}");
    assert!(html.contains("Hello **world**"), "{html}");
    // The hint tells the author the field takes Markdown.
    assert!(html.to_lowercase().contains("markdown"), "{html}");
    assert!(html.contains("autumn-rich-text"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_renders_a_minimal_markdown_toolbar() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let html = rich_text_area(&cs, "body", "Body").into_string();

    // A labeled group, announced as one unit rather than loose text before the editor.
    assert!(html.contains(r#"role="group""#), "{html}");
    assert!(html.contains("autumn-rich-text__toolbar"), "{html}");
    assert!(
        html.to_lowercase()
            .contains(r#"aria-label="markdown formatting"#),
        "{html}"
    );

    // Every syntax the allowlist renders.
    for token in [
        "**bold**",
        "_italic_",
        "[text](url)",
        "- item",
        "# Heading",
        "> quote",
    ] {
        assert!(
            html.contains(&maud::html! { (token) }.into_string()),
            "toolbar is missing the {token:?} affordance:\n{html}"
        );
    }

    // No JavaScript, and no button that would do nothing without it.
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("<button"), "{html}");
    assert!(!html.contains("onclick"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_escapes_the_editor_value() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: "</textarea><script>alert(1)</script>".into(),
    });
    let html = rich_text_area(&cs, "body", "Body").into_string();
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("</textarea><script"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_describes_itself_with_hint_and_errors() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let ok = rich_text_area(&cs, "body", "Body").into_string();
    // Error-free: described by the hint alone, never a dangling error id.
    assert!(ok.contains(r#"aria-describedby="body-hint""#), "{ok}");
    assert!(ok.contains(r#"aria-invalid="false""#), "{ok}");

    let mut errors = HashMap::new();
    errors.insert("body".to_string(), vec!["must not be blank".to_string()]);
    let cs = Changeset::from_errors(
        F {
            body: String::new(),
        },
        errors,
    );
    let bad = rich_text_area(&cs, "body", "Body").into_string();
    assert!(
        bad.contains(r#"aria-describedby="body-hint body-error""#),
        "{bad}"
    );
    assert!(bad.contains(r#"aria-invalid="true""#), "{bad}");
    assert!(bad.contains(r#"role="alert""#), "{bad}");
    assert!(bad.contains("must not be blank"), "{bad}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_htmx_wires_a_live_preview_with_no_javascript() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F { body: "hi".into() });
    let html = rich_text_area_htmx(&cs, "body", "Body", "/posts/preview/body").into_string();
    assert!(html.contains(r#"hx-post="/posts/preview/body""#), "{html}");
    assert!(html.contains(r##"hx-target="#body-preview""##), "{html}");
    assert!(html.contains(r#"hx-swap="innerHTML""#), "{html}");
    assert!(html.contains("hx-trigger="), "{html}");
    // The one-time submit token must not be spent by preview requests.
    assert!(html.contains(r#"hx-params="not _submit_token""#), "{html}");
    // Not an `aria-live` region: it re-renders on every pause in typing.
    assert!(html.contains(r#"id="body-preview""#), "{html}");
    assert!(!html.contains("aria-live"), "{html}");
    assert!(html.contains(r#"role="region""#), "{html}");
    assert!(html.contains("aria-labelledby="), "{html}");
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("onkeyup"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn rich_text_area_htmx_with_token_field_filters_the_configured_field() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: String::new(),
    });
    let html = rich_text_area_htmx_with_token_field(
        &cs,
        "body",
        "Body",
        "/posts/preview/body",
        "_one_time",
    )
    .into_string();
    assert!(html.contains(r#"hx-params="not _one_time""#), "{html}");
    assert!(!html.contains("_submit_token"), "{html}");
}

#[cfg(all(feature = "maud", feature = "markdown"))]
#[test]
fn rich_text_area_htmx_preview_pane_is_prerendered_and_sanitized() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let cs = Changeset::new(F {
        body: "**bold** [x](javascript:alert(1))".into(),
    });
    let html = rich_text_area_htmx(&cs, "body", "Body", "/posts/preview/body").into_string();
    // A 422 re-render shows the preview before the first keystroke...
    assert!(html.contains("<strong>bold</strong>"), "{html}");
    // ...through the same sanitizer. Checked in the pane only: the textarea holds the escaped
    // Markdown source.
    let pane = html
        .split_once(r#"id="body-preview""#)
        .expect("preview pane present")
        .1;
    assert!(!pane.to_ascii_lowercase().contains("javascript:"), "{pane}");
    assert!(!pane.contains("href="), "{pane}");
    assert!(
        html.contains("[x](javascript:alert(1))</textarea>"),
        "{html}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn changeset_form_exposes_the_rich_text_helpers() {
    #[derive(serde::Serialize)]
    struct F {
        body: String,
    }
    let form = ChangesetForm {
        changeset: Changeset::new(F { body: "hi".into() }),
        csrf_token: None,
        csrf_field: "_csrf".to_owned(),
        files: None,
    };
    assert_eq!(
        form.rich_text_area("body", "Body").into_string(),
        rich_text_area(&form.changeset, "body", "Body").into_string()
    );
    assert_eq!(
        form.rich_text_area_htmx("body", "Body", "/p").into_string(),
        rich_text_area_htmx(&form.changeset, "body", "Body", "/p").into_string()
    );
}

#[cfg(feature = "maud")]
#[test]
fn required_text_input_emits_aria_required() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = required_text_input(&cs, "name", "Name").into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("required"), "{html}");
    assert!(html.contains(r#"name="name""#), "{html}");
    assert!(html.contains("Name"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_text_input_preserves_error_handling() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let mut errors = HashMap::new();
    errors.insert("name".to_string(), vec!["required".to_string()]);
    let cs = Changeset::from_errors(
        F {
            name: String::new(),
        },
        errors,
    );
    let html = required_text_input(&cs, "name", "Name").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn aria_live_region_renders_role_status() {
    let html = aria_live_region("status-msg", "").into_string();
    assert!(html.contains(r#"role="status""#), "{html}");
    assert!(html.contains(r#"aria-live="polite""#), "{html}");
    assert!(html.contains(r#"id="status-msg""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn aria_live_region_renders_message_content() {
    let html = aria_live_region("status-msg", "Form submitted").into_string();
    assert!(html.contains("Form submitted"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn skip_link_renders_anchor_with_href() {
    let html = skip_link("#main-content", "Skip to main content").into_string();
    assert!(html.contains(r##"href="#main-content""##), "{html}");
    assert!(html.contains("Skip to main content"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn skip_link_has_visually_hidden_class_for_focus_reveal() {
    let html = skip_link("#main", "Skip").into_string();
    assert!(html.contains("skip-link"), "{html}");
}

// ── Stable wrapper IDs ────────────────────────────────────

#[cfg(feature = "maud")]
#[test]
fn text_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = text_input(&cs, "name", "Name").into_string();
    assert!(html.contains(r#"id="name-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn password_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        password: String,
    }
    let cs = Changeset::new(F {
        password: String::new(),
    });
    let html = password_input(&cs, "password", "Password").into_string();
    assert!(html.contains(r#"id="password-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn textarea_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        bio: String,
    }
    let cs = Changeset::new(F {
        bio: "Hello".into(),
    });
    let html = textarea_input(&cs, "bio", "Bio").into_string();
    assert!(html.contains(r#"id="bio-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_text_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = required_text_input(&cs, "name", "Name").into_string();
    assert!(html.contains(r#"id="name-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_number_input_emits_aria_required() {
    #[derive(serde::Serialize)]
    struct F {
        age: i32,
    }
    let cs = Changeset::new(F { age: 30 });
    let html = required_number_input(&cs, "age", "Age", Some("1")).into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("required"), "{html}");
    assert!(html.contains(r#"type="number""#), "{html}");
    assert!(html.contains(r#"name="age""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_number_input_preserves_error_handling() {
    #[derive(serde::Serialize)]
    struct F {
        age: i32,
    }
    let mut errors = HashMap::new();
    errors.insert("age".to_string(), vec!["must be positive".to_string()]);
    let cs = Changeset::from_errors(F { age: -1 }, errors);
    let html = required_number_input(&cs, "age", "Age", Some("1")).into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("must be positive"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_datetime_input_emits_aria_required() {
    #[derive(serde::Serialize)]
    struct F {
        scheduled_at: String,
    }
    let cs = Changeset::new(F {
        scheduled_at: "2026-01-01T12:00:00".into(),
    });
    let html = required_datetime_input(&cs, "scheduled_at", "Scheduled at").into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("required"), "{html}");
    assert!(html.contains(r#"type="datetime-local""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_select_input_emits_aria_required() {
    #[derive(serde::Serialize)]
    struct F {
        status: String,
    }
    let cs = Changeset::new(F {
        status: "draft".into(),
    });
    let html = required_select_input(
        &cs,
        "status",
        "Status",
        &[("draft", "Draft"), ("published", "Published")],
    )
    .into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("required"), "{html}");
    assert!(html.contains("<select"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_select_input_preserves_error_handling() {
    #[derive(serde::Serialize)]
    struct F {
        status: String,
    }
    let mut errors = HashMap::new();
    errors.insert("status".to_string(), vec!["is required".to_string()]);
    let cs = Changeset::from_errors(
        F {
            status: String::new(),
        },
        errors,
    );
    let html = required_select_input(&cs, "status", "Status", &[("draft", "Draft")]).into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("is required"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_text_input_htmx_emits_aria_required() {
    #[derive(serde::Serialize)]
    struct F {
        title: String,
    }
    let cs = Changeset::new(F {
        title: "Hello".into(),
    });
    let html =
        required_text_input_htmx(&cs, "title", "Title", "/posts/validate/title").into_string();
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("required"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_text_input_htmx_preserves_htmx_attributes() {
    #[derive(serde::Serialize)]
    struct F {
        title: String,
    }
    let cs = Changeset::new(F {
        title: String::new(),
    });
    let html =
        required_text_input_htmx(&cs, "title", "Title", "/posts/validate/title").into_string();
    assert!(
        html.contains(r#"hx-post="/posts/validate/title""#),
        "{html}"
    );
    assert!(html.contains(r#"hx-trigger="change""#), "{html}");
    assert!(
        html.contains(r#"hx-target="closest [data-autumn-field-wrapper]""#),
        "{html}"
    );
    assert!(html.contains(r#"hx-swap="outerHTML""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn required_text_input_htmx_preserves_error_handling() {
    #[derive(serde::Serialize)]
    struct F {
        title: String,
    }
    let mut errors = HashMap::new();
    errors.insert("title".to_string(), vec!["is required".to_string()]);
    let cs = Changeset::from_errors(
        F {
            title: String::new(),
        },
        errors,
    );
    let html =
        required_text_input_htmx(&cs, "title", "Title", "/posts/validate/title").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("is required"), "{html}");
}

// ── text_input_htmx ────────────────────────────────

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_wrapper_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(html.contains(r#"id="name-field""#), "{html}");
    assert!(
        html.contains(r#"data-autumn-field-wrapper="name""#),
        "{html}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_renders_hx_post() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(html.contains(r#"hx-post="/validate/name""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_renders_hx_trigger_change() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    let html = text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(html.contains(r#"hx-trigger="change""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_renders_hx_target_and_swap() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    let html = text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(
        html.contains(r#"hx-target="closest [data-autumn-field-wrapper]""#),
        "{html}"
    );
    assert!(html.contains(r#"hx-swap="outerHTML""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_target_is_safe_for_nested_field_names() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    let html = text_input_htmx(&cs, "address.street", "Street", "/validate/street").into_string();
    assert!(html.contains(r#"id="address.street-field""#), "{html}");
    assert!(
        html.contains(r#"hx-target="closest [data-autumn-field-wrapper]""#),
        "{html}"
    );
    assert!(
        !html.contains("hx-target=\"#address.street-field\""),
        "{html}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_includes_all_form_fields() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    let html = text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(html.contains(r#"hx-include="closest form""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_drops_submit_token_param() {
    // The inline-validation POST `hx-include`s the whole form, including the one-time
    // `_submit_token` (#1360). `SubmitTokenLayer` consumes it on any mutating POST, so without
    // `hx-params` the first validation would spend it and the real submit would replay.
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    let plain = text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(
        plain.contains(r#"hx-params="not _submit_token""#),
        "{plain}"
    );
    let required = required_text_input_htmx(&cs, "name", "Name", "/validate/name").into_string();
    assert!(
        required.contains(r#"hx-params="not _submit_token""#),
        "{required}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_with_token_field_filters_custom_field() {
    // A custom `[security.submit_token].field_name` is the name excluded, not the default
    // (#1843).
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    let plain = text_input_htmx_with_token_field(&cs, "name", "Name", "/validate/name", "csrf_tok")
        .into_string();
    assert!(plain.contains(r#"hx-params="not csrf_tok""#), "{plain}");
    assert!(!plain.contains("_submit_token"), "{plain}");

    let required = required_text_input_htmx_with_token_field(
        &cs,
        "name",
        "Name",
        "/validate/name",
        "csrf_tok",
    )
    .into_string();
    assert!(
        required.contains(r#"hx-params="not csrf_tok""#),
        "{required}"
    );
    assert!(!required.contains("_submit_token"), "{required}");
}

#[cfg(feature = "maud")]
#[test]
fn with_token_field_default_matches_legacy_helpers() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: String::new(),
    });
    assert_eq!(
        text_input_htmx_with_token_field(&cs, "name", "Name", "/validate/name", "_submit_token")
            .into_string(),
        text_input_htmx(&cs, "name", "Name", "/validate/name").into_string(),
    );
    assert_eq!(
        required_text_input_htmx_with_token_field(
            &cs,
            "name",
            "Name",
            "/validate/name",
            "_submit_token",
        )
        .into_string(),
        required_text_input_htmx(&cs, "name", "Name", "/validate/name").into_string(),
    );
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_valid_state_no_error_markup() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let cs = Changeset::new(F {
        name: "Alice".into(),
    });
    let html = text_input_htmx(&cs, "name", "Name", "/v").into_string();
    assert!(!html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains(r#"aria-invalid="false""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_invalid_preserves_value_and_shows_errors() {
    #[derive(serde::Serialize)]
    struct F {
        name: String,
    }
    let mut errors = HashMap::new();
    errors.insert("name".to_string(), vec!["too short".to_string()]);
    let cs = Changeset::from_errors(F { name: "ab".into() }, errors);
    let html = text_input_htmx(&cs, "name", "Name", "/v").into_string();
    assert!(html.contains(r#"value="ab""#), "{html}");
    assert!(html.contains("too short"), "{html}");
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn text_input_htmx_invalid_has_describedby_link() {
    #[derive(serde::Serialize)]
    struct F {
        email: String,
    }
    let mut errors = HashMap::new();
    errors.insert("email".to_string(), vec!["invalid".to_string()]);
    let cs = Changeset::from_errors(F { email: "x".into() }, errors);
    let html = text_input_htmx(&cs, "email", "Email", "/v").into_string();
    assert!(html.contains("email-error"), "{html}");
    assert!(html.contains(r#"aria-describedby="email-error""#), "{html}");
}

// ── Typed inputs: checkbox_input / number_input / date_input /
//    datetime_input / select_input (issue #1131) ────────────────

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_renders_type_checkbox() {
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    let cs = Changeset::new(F { active: false });
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(html.contains(r#"type="checkbox""#), "{html}");
    assert!(html.contains(r#"name="active""#), "{html}");
    assert!(html.contains("Active"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_unchecked_when_value_false() {
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    let cs = Changeset::new(F { active: false });
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(!html.contains("checked"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_checked_when_value_true() {
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    let cs = Changeset::new(F { active: true });
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(html.contains("checked"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_never_emits_a_hidden_fallback() {
    // A hidden "false" sibling would make a checked box send the key twice
    // (`field=false&field=true`), which the decoders reject for a `bool`. The unchecked state
    // comes from `#[serde(default)]` on the field instead.
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    let cs = Changeset::new(F { active: false });
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(!html.contains(r#"type="hidden""#), "{html}");
    assert_eq!(
        html.matches(r#"name="active""#).count(),
        1,
        "checkbox_input must emit exactly one input named `active` \
             (a second `name=\"active\"` sibling would duplicate the key \
             on submission): {html}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_round_trips_through_real_url_decode_when_checked() {
    // Decodes what a browser sends for a checked box through both decoders: axum's `Form`
    // (`serde_urlencoded`) and `ChangesetForm`'s (`from_urlencoded`).
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default)]
        active: bool,
    }
    let cs = Changeset::new(F { active: true });
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(html.contains("checked"), "{html}");

    // A checked box submits `active=true` and nothing else.
    let decoded: Decoded = serde_urlencoded::from_str("active=true").unwrap();
    assert!(decoded.active);
    let decoded: Decoded = from_urlencoded(b"active=true").unwrap();
    assert!(decoded.active);
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_round_trips_through_real_url_decode_when_unchecked() {
    // An unchecked box submits no `active` key; `#[serde(default)]` recovers `false`.
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default)]
        active: bool,
    }
    let decoded: Decoded = serde_urlencoded::from_str("").unwrap();
    assert!(!decoded.active);
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    let cs = Changeset::new(F { active: false });
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(html.contains(r#"id="active-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn checkbox_input_emits_aria_invalid_and_errors() {
    #[derive(serde::Serialize)]
    struct F {
        active: bool,
    }
    let mut errors = HashMap::new();
    errors.insert("active".to_string(), vec!["must be true".to_string()]);
    let cs = Changeset::from_errors(F { active: false }, errors);
    let html = checkbox_input(&cs, "active", "Active").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("must be true"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn number_input_renders_type_number() {
    #[derive(serde::Serialize)]
    struct F {
        age: i32,
    }
    let cs = Changeset::new(F { age: 30 });
    let html = number_input(&cs, "age", "Age", Some("1")).into_string();
    assert!(html.contains(r#"type="number""#), "{html}");
    assert!(html.contains(r#"name="age""#), "{html}");
    assert!(html.contains(r#"value="30""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn number_input_renders_step_when_provided() {
    #[derive(serde::Serialize)]
    struct F {
        price: f64,
    }
    let cs = Changeset::new(F { price: 9.99 });
    let html = number_input(&cs, "price", "Price", Some("0.01")).into_string();
    assert!(html.contains(r#"step="0.01""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn number_input_omits_step_when_none() {
    #[derive(serde::Serialize)]
    struct F {
        age: i32,
    }
    let cs = Changeset::new(F { age: 30 });
    let html = number_input(&cs, "age", "Age", None).into_string();
    assert!(!html.contains("step="), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn number_input_emits_aria_invalid_and_errors() {
    #[derive(serde::Serialize)]
    struct F {
        age: i32,
    }
    let mut errors = HashMap::new();
    errors.insert("age".to_string(), vec!["must be positive".to_string()]);
    let cs = Changeset::from_errors(F { age: -1 }, errors);
    let html = number_input(&cs, "age", "Age", None).into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("must be positive"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn number_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        age: i32,
    }
    let cs = Changeset::new(F { age: 30 });
    let html = number_input(&cs, "age", "Age", None).into_string();
    assert!(html.contains(r#"id="age-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn date_input_renders_type_date() {
    #[derive(serde::Serialize)]
    struct F {
        born_on: String,
    }
    let cs = Changeset::new(F {
        born_on: "2024-03-15".into(),
    });
    let html = date_input(&cs, "born_on", "Born on").into_string();
    assert!(html.contains(r#"type="date""#), "{html}");
    assert!(html.contains(r#"value="2024-03-15""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn date_input_normalizes_full_timestamp_to_date_only() {
    #[derive(serde::Serialize)]
    struct F {
        born_on: String,
    }
    let cs = Changeset::new(F {
        born_on: "2024-03-15T10:30:00Z".into(),
    });
    let html = date_input(&cs, "born_on", "Born on").into_string();
    assert!(html.contains(r#"value="2024-03-15""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn date_input_normalizes_space_separated_datetime_to_date_only() {
    // Some database drivers and older stored values put a space between date and time.
    #[derive(serde::Serialize)]
    struct F {
        born_on: String,
    }
    let cs = Changeset::new(F {
        born_on: "2024-03-15 10:30:00".into(),
    });
    let html = date_input(&cs, "born_on", "Born on").into_string();
    assert!(html.contains(r#"value="2024-03-15""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn date_input_emits_aria_invalid_and_errors() {
    #[derive(serde::Serialize)]
    struct F {
        born_on: String,
    }
    let mut errors = HashMap::new();
    errors.insert("born_on".to_string(), vec!["required".to_string()]);
    let cs = Changeset::from_errors(
        F {
            born_on: String::new(),
        },
        errors,
    );
    let html = date_input(&cs, "born_on", "Born on").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("required"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_renders_type_datetime_local() {
    #[derive(serde::Serialize)]
    struct F {
        starts_at: String,
    }
    let cs = Changeset::new(F {
        starts_at: "2024-03-15T10:30:00".into(),
    });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    assert!(html.contains(r#"type="datetime-local""#), "{html}");
    // Seconds are always written, so an untouched submission decodes to the same value.
    assert!(html.contains(r#"value="2024-03-15T10:30:00""#), "{html}");
    // The default step is one minute, so a value with seconds would fail step validation.
    assert!(html.contains(r#"step="any""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_normalizes_rfc3339_with_offset_to_local_shape() {
    #[derive(serde::Serialize)]
    struct F {
        starts_at: String,
    }
    let cs = Changeset::new(F {
        starts_at: "2024-03-15T10:30:00Z".into(),
    });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    // Browsers reject a `Z` or offset in a `datetime-local` value.
    assert!(html.contains(r#"value="2024-03-15T10:30:00""#), "{html}");
    assert!(!html.contains(r#"value="2024-03-15T10:30:00Z""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_normalizes_space_separated_datetime() {
    // Some database drivers and older stored values use a space, which
    // `<input type="datetime-local">` rejects: it requires `T`.
    #[derive(serde::Serialize)]
    struct F {
        starts_at: String,
    }
    let cs = Changeset::new(F {
        starts_at: "2024-03-15 10:30:00".into(),
    });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    assert!(html.contains(r#"value="2024-03-15T10:30:00""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_emits_aria_invalid_and_errors() {
    #[derive(serde::Serialize)]
    struct F {
        starts_at: String,
    }
    let mut errors = HashMap::new();
    errors.insert("starts_at".to_string(), vec!["required".to_string()]);
    let cs = Changeset::from_errors(
        F {
            starts_at: String::new(),
        },
        errors,
    );
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("required"), "{html}");
}

#[cfg(feature = "maud")]
fn rendered_value(html: &str) -> &str {
    html.split("value=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("value attribute present")
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_value_round_trips_through_the_civil_default_deserialize() {
    // The pre-filled value, submitted untouched, must decode into a plain
    // `civil::DateTime` field.
    #[derive(serde::Serialize)]
    struct F {
        starts_at: jiff::civil::DateTime,
    }
    #[derive(serde::Deserialize)]
    struct Decoded {
        starts_at: jiff::civil::DateTime,
    }
    let stored = jiff::civil::date(2024, 3, 15).at(10, 30, 56, 0);
    let cs = Changeset::new(F { starts_at: stored });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();

    // Submit the rendered value as a browser would on a no-op edit.
    let value = rendered_value(&html);
    assert_eq!(value, "2024-03-15T10:30:56");
    let body = format!("starts_at={value}");
    let decoded: Decoded = serde_urlencoded::from_str(&body).expect("pre-filled value must decode");
    assert_eq!(decoded.starts_at, stored);
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_keeps_a_fraction_and_writes_zero_seconds() {
    #[derive(serde::Serialize)]
    struct F {
        starts_at: jiff::civil::DateTime,
    }
    let cs = Changeset::new(F {
        starts_at: jiff::civil::date(2024, 3, 15).at(10, 30, 0, 0),
    });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    assert_eq!(rendered_value(&html), "2024-03-15T10:30:00");
    let cs = Changeset::new(F {
        starts_at: jiff::civil::date(2024, 3, 15).at(10, 30, 56, 123_000_000),
    });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    assert_eq!(rendered_value(&html), "2024-03-15T10:30:56.123");
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_value_round_trips_for_a_timestamp_with_deserialize_helper() {
    // The rendered value has no offset, which the default `Deserialize` for
    // `Timestamp` rejects; `deserialize_datetime_local_utc` accepts it.
    #[derive(serde::Serialize)]
    struct F {
        starts_at: jiff::Timestamp,
    }
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_datetime_local_utc")]
        starts_at: jiff::Timestamp,
    }
    let stored: jiff::Timestamp = "2024-03-15T10:30:56Z".parse().unwrap();
    let cs = Changeset::new(F { starts_at: stored });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    let value = rendered_value(&html);
    // `datetime-local` takes no offset.
    assert!(!value.contains('Z') && !value.contains('+'), "{value}");

    let body = format!("starts_at={value}");
    let decoded: Decoded = serde_urlencoded::from_str(&body).expect("pre-filled value must decode");
    assert_eq!(decoded.starts_at, stored);
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_datetime_local_utc_reads_a_value_without_seconds() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_datetime_local_utc")]
        starts_at: jiff::Timestamp,
    }
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T10:30").unwrap();
    assert_eq!(
        decoded.starts_at,
        "2024-03-15T10:30:00Z".parse::<jiff::Timestamp>().unwrap()
    );
}

#[test]
fn deserialize_datetime_local_utc_accepts_rfc3339_with_offset() {
    // The same struct often serves JSON API bodies, so RFC 3339 with an offset still decodes.
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_datetime_local_utc")]
        starts_at: jiff::Timestamp,
    }
    let expected: jiff::Timestamp = "2024-03-15T10:30:56Z".parse().unwrap();
    let decoded: Decoded = serde_json::from_str(r#"{"starts_at":"2024-03-15T10:30:56Z"}"#).unwrap();
    assert_eq!(decoded.starts_at, expected);
    // +09:00 wall clock 19:30:56 is the same instant.
    let decoded: Decoded =
        serde_json::from_str(r#"{"starts_at":"2024-03-15T19:30:56+09:00"}"#).unwrap();
    assert_eq!(decoded.starts_at, expected);
}

#[test]
fn deserialize_datetime_local_utc_rejects_garbage() {
    #[derive(Debug, serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_datetime_local_utc")]
        #[allow(dead_code)]
        starts_at: jiff::Timestamp,
    }
    for bad in [
        "",
        "2024-03-15",
        "2024-03-15T10",
        "not a date",
        "2024-13-01T10:30",
    ] {
        let body = serde_json::json!({ "starts_at": bad }).to_string();
        assert!(
            serde_json::from_str::<Decoded>(&body).is_err(),
            "{bad:?} must not decode"
        );
    }
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_datetime_local_utc_option_absent_key_is_none() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default, deserialize_with = "deserialize_datetime_local_utc_option")]
        starts_at: Option<jiff::Timestamp>,
    }
    let decoded: Decoded = serde_urlencoded::from_str("").unwrap();
    assert_eq!(decoded.starts_at, None);
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_datetime_local_utc_option_present_key_is_some() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default, deserialize_with = "deserialize_datetime_local_utc_option")]
        starts_at: Option<jiff::Timestamp>,
    }
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T10:30:56").unwrap();
    assert_eq!(
        decoded.starts_at,
        Some("2024-03-15T10:30:56Z".parse::<jiff::Timestamp>().unwrap())
    );
}

#[test]
fn deserialize_datetime_local_local_interprets_offsetless_as_local_wall_clock() {
    // An offsetless value is a wall clock in the server's zone. Midday is outside every
    // real zone's DST transition, so this holds in any host `TZ`.
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_datetime_local_local")]
        starts_at: jiff::ZonedDateTime,
    }
    let decoded: Decoded = serde_json::from_str(r#"{"starts_at":"2024-03-15T12:30:56"}"#).unwrap();
    assert_eq!(
        decoded.starts_at.datetime(),
        jiff::civil::date(2024, 3, 15).at(12, 30, 56, 0)
    );
    assert_eq!(decoded.starts_at.time_zone(), &server_time_zone());

    // A minute-granularity picker drops the seconds.
    let decoded: Decoded = serde_json::from_str(r#"{"starts_at":"2024-03-15T12:30"}"#).unwrap();
    assert_eq!(
        decoded.starts_at.datetime(),
        jiff::civil::date(2024, 3, 15).at(12, 30, 0, 0)
    );
}

#[test]
fn deserialize_datetime_local_local_accepts_rfc3339_with_offset() {
    // The same struct often serves JSON API bodies, so RFC 3339 with an offset still decodes,
    // converted to the server's zone.
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_datetime_local_local")]
        starts_at: jiff::ZonedDateTime,
    }
    let expected: jiff::Timestamp = "2024-03-15T10:30:56Z".parse().unwrap();
    let decoded: Decoded = serde_json::from_str(r#"{"starts_at":"2024-03-15T10:30:56Z"}"#).unwrap();
    assert_eq!(decoded.starts_at.timestamp(), expected);
    assert_eq!(decoded.starts_at.time_zone(), &server_time_zone());
    // +09:00 wall clock 19:30:56 is the same instant.
    let decoded: Decoded =
        serde_json::from_str(r#"{"starts_at":"2024-03-15T19:30:56+09:00"}"#).unwrap();
    assert_eq!(decoded.starts_at.timestamp(), expected);
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_datetime_local_local_option_absent_and_empty_are_none() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default, deserialize_with = "deserialize_datetime_local_local_option")]
        starts_at: Option<jiff::ZonedDateTime>,
    }
    let decoded: Decoded = serde_urlencoded::from_str("").unwrap();
    assert_eq!(decoded.starts_at, None);
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=").unwrap();
    assert_eq!(decoded.starts_at, None);
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T12:30:56").unwrap();
    assert_eq!(
        decoded.starts_at.map(|zdt| zdt.datetime()),
        Some(jiff::civil::date(2024, 3, 15).at(12, 30, 56, 0))
    );
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_naive_datetime_local_reads_a_value_without_seconds() {
    // A value edited in the native picker can lack seconds, unlike the pre-filled one.
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_naive_datetime_local")]
        starts_at: jiff::civil::DateTime,
    }
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T10:30").unwrap();
    assert_eq!(
        decoded.starts_at,
        jiff::civil::date(2024, 3, 15).at(10, 30, 0, 0)
    );
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_naive_datetime_local_preserves_seconds_when_present() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_naive_datetime_local")]
        starts_at: jiff::civil::DateTime,
    }
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T10:30:56").unwrap();
    assert_eq!(
        decoded.starts_at,
        jiff::civil::date(2024, 3, 15).at(10, 30, 56, 0)
    );
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T10:30:56.250").unwrap();
    assert_eq!(
        decoded.starts_at,
        jiff::civil::date(2024, 3, 15).at(10, 30, 56, 250_000_000)
    );
}

#[test]
fn deserialize_naive_datetime_local_rejects_an_offset_or_a_bare_date() {
    #[derive(Debug, serde::Deserialize)]
    struct Decoded {
        #[serde(deserialize_with = "deserialize_naive_datetime_local")]
        #[allow(dead_code)]
        starts_at: jiff::civil::DateTime,
    }
    for bad in [
        "2024-03-15",
        "2024-03-15T10:30:56Z",
        "2024-03-15T10:30:56+02:00",
        "x",
    ] {
        let body = serde_json::json!({ "starts_at": bad }).to_string();
        assert!(
            serde_json::from_str::<Decoded>(&body).is_err(),
            "{bad:?} must not decode"
        );
    }
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_naive_datetime_local_option_absent_key_is_none() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default, deserialize_with = "deserialize_naive_datetime_local_option")]
        starts_at: Option<jiff::civil::DateTime>,
    }
    let decoded: Decoded = serde_urlencoded::from_str("").unwrap();
    assert_eq!(decoded.starts_at, None);
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_naive_datetime_local_option_empty_value_is_none() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default, deserialize_with = "deserialize_naive_datetime_local_option")]
        starts_at: Option<jiff::civil::DateTime>,
    }
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=").unwrap();
    assert_eq!(decoded.starts_at, None);
}

#[cfg(feature = "maud")]
#[test]
fn deserialize_naive_datetime_local_option_present_key_is_some() {
    #[derive(serde::Deserialize)]
    struct Decoded {
        #[serde(default, deserialize_with = "deserialize_naive_datetime_local_option")]
        starts_at: Option<jiff::civil::DateTime>,
    }
    let decoded: Decoded = serde_urlencoded::from_str("starts_at=2024-03-15T10:30").unwrap();
    assert_eq!(
        decoded.starts_at,
        Some(jiff::civil::date(2024, 3, 15).at(10, 30, 0, 0))
    );
}

#[cfg(feature = "maud")]
#[test]
fn datetime_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        starts_at: String,
    }
    let cs = Changeset::new(F {
        starts_at: "2024-03-15T10:30:00".into(),
    });
    let html = datetime_input(&cs, "starts_at", "Starts at").into_string();
    assert!(html.contains(r#"id="starts_at-field""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn select_input_renders_select_element_with_options() {
    #[derive(serde::Serialize)]
    struct F {
        status: String,
    }
    let cs = Changeset::new(F {
        status: "draft".into(),
    });
    let options = [("draft", "Draft"), ("published", "Published")];
    let html = select_input(&cs, "status", "Status", &options).into_string();
    assert!(html.contains("<select"), "{html}");
    assert!(html.contains(r#"name="status""#), "{html}");
    assert!(html.contains(r#"value="draft""#), "{html}");
    assert!(html.contains("Draft"), "{html}");
    assert!(html.contains(r#"value="published""#), "{html}");
    assert!(html.contains("Published"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn select_input_marks_current_value_selected() {
    #[derive(serde::Serialize)]
    struct F {
        status: String,
    }
    let cs = Changeset::new(F {
        status: "published".into(),
    });
    let options = [("draft", "Draft"), ("published", "Published")];
    let html = select_input(&cs, "status", "Status", &options).into_string();
    assert!(html.contains(r#"value="published" selected"#), "{html}");
    assert!(!html.contains(r#"value="draft" selected"#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn select_input_emits_aria_invalid_and_errors() {
    #[derive(serde::Serialize)]
    struct F {
        status: String,
    }
    let mut errors = HashMap::new();
    errors.insert("status".to_string(), vec!["required".to_string()]);
    let cs = Changeset::from_errors(
        F {
            status: String::new(),
        },
        errors,
    );
    let options = [("draft", "Draft"), ("published", "Published")];
    let html = select_input(&cs, "status", "Status", &options).into_string();
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("required"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn select_input_wrapper_div_has_stable_id() {
    #[derive(serde::Serialize)]
    struct F {
        status: String,
    }
    let cs = Changeset::new(F {
        status: "draft".into(),
    });
    let options = [("draft", "Draft"), ("published", "Published")];
    let html = select_input(&cs, "status", "Status", &options).into_string();
    assert!(html.contains(r#"id="status-field""#), "{html}");
}

// ── form_for (issue #1135) ────────────────────────────────────

#[cfg(feature = "maud")]
#[derive(serde::Serialize)]
struct FormForTestModel {
    title: String,
    views: i32,
    published: bool,
}

#[cfg(feature = "maud")]
impl FormModel for FormForTestModel {
    fn form_fields() -> Vec<FormField> {
        vec![
            FormField::new("title", "Title", FieldControl::Text, true),
            FormField::new("views", "Views", FieldControl::Number { step: None }, false),
            FormField::new("published", "Published", FieldControl::Checkbox, false),
        ]
    }
}

#[cfg(feature = "maud")]
fn blank_form_for_model() -> FormForTestModel {
    FormForTestModel {
        title: String::new(),
        views: 0,
        published: false,
    }
}

#[cfg(feature = "maud")]
#[test]
fn form_for_prefills_serde_renamed_field_via_value_name() {
    // `title` serializes as "headline" and `field_value` reads serialized output, so the
    // pre-fill must go through `value_name`.
    #[derive(serde::Serialize)]
    struct RenamedModel {
        #[serde(rename = "headline")]
        title: String,
    }
    impl FormModel for RenamedModel {
        fn form_fields() -> Vec<FormField> {
            vec![
                FormField::new("title", "Title", FieldControl::Text, true)
                    .with_value_name("headline"),
            ]
        }
    }

    let mut errors = HashMap::new();
    errors.insert("title".to_string(), vec!["too short".to_string()]);
    let cs = Changeset::from_errors(
        RenamedModel {
            title: "Hello".into(),
        },
        errors,
    );
    let html = form_for(&cs, "/posts", "post").render().into_string();

    // The POST key / id stays the Rust identifier…
    assert!(html.contains(r#"name="title""#), "{html}");
    assert!(!html.contains(r#"name="headline""#), "{html}");
    // …the value is pre-filled through the serialized key…
    assert!(html.contains(r#"value="Hello""#), "{html}");
    // …and errors stay keyed by the identifier.
    assert!(html.contains("too short"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_renders_form_tag_csrf_and_submit() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .csrf("tok123")
        .render()
        .into_string();
    assert!(html.contains("<form"), "{html}");
    assert!(html.contains(r#"name="_csrf""#), "{html}");
    assert!(html.contains(r#"value="tok123""#), "{html}");
    assert!(html.contains(r#"type="submit""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_method_override_emits_hidden_input() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts/1", "PUT").render().into_string();
    assert!(html.contains(r#"name="_method""#), "{html}");
    assert!(html.contains(r#"value="PUT""#), "{html}");
    assert!(html.contains(r#"method="post""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_renders_one_control_per_field() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post").render().into_string();
    assert!(html.contains(r#"name="title""#), "{html}");
    assert!(html.contains(r#"name="views""#), "{html}");
    assert!(html.contains(r#"name="published""#), "{html}");
    assert!(html.contains(r#"type="checkbox""#), "{html}");
    assert!(html.contains(r#"type="number""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_prefills_values() {
    let cs = Changeset::new(FormForTestModel {
        title: "Hello".into(),
        ..blank_form_for_model()
    });
    let html = form_for(&cs, "/posts", "post").render().into_string();
    assert!(html.contains(r#"value="Hello""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_renders_inline_error_adjacent() {
    let mut errors = HashMap::new();
    errors.insert("title".to_string(), vec!["can't be blank".to_string()]);
    let cs = Changeset::from_errors(blank_form_for_model(), errors);
    let html = form_for(&cs, "/posts", "post").render().into_string();
    assert!(html.contains("can't be blank"), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_exclude_drops_field() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .exclude("published")
        .render()
        .into_string();
    assert!(!html.contains(r#"name="published""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_override_field_changes_control() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .override_field(
            "title",
            FieldControl::Select {
                options: vec![("a".into(), "A".into())],
            },
        )
        .render()
        .into_string();
    assert!(html.contains("<select"), "{html}");
    assert!(html.contains(r#"name="title""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_override_label() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .override_label("title", "Headline")
        .render()
        .into_string();
    assert!(html.contains("Headline"), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_append_inserts_before_submit() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .append(maud::html! { input type="password" name="confirm" aria-label="Confirm password"; })
        .render()
        .into_string();
    let append_idx = html
        .find(r#"name="confirm""#)
        .expect("append markup missing");
    let submit_idx = html
        .find(r#"type="submit""#)
        .expect("submit button missing");
    assert!(append_idx < submit_idx, "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_prepend_inserts_before_fields() {
    // A prepended hidden field (a one-time submit token, #1360) goes right after the CSRF
    // input, before every derived field, so a body-scanning middleware finds it even when a
    // field carries a large value.
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .csrf("tok")
        .prepend(maud::html! { input type="hidden" name="_submit_token" value="st"; })
        .render()
        .into_string();
    let csrf_idx = html.find(r#"name="_csrf""#).expect("csrf input missing");
    let prepend_idx = html
        .find(r#"name="_submit_token""#)
        .expect("prepend markup missing");
    let first_field_idx = html.find(r#"name="title""#).expect("derived field missing");
    assert!(
        csrf_idx < prepend_idx && prepend_idx < first_field_idx,
        "prepended token must sit after csrf and before the first derived field: {html}"
    );
}

#[cfg(feature = "maud")]
#[test]
fn form_for_required_date_field_renders_required_attribute() {
    let cs = Changeset::new(blank_form_for_model());
    // `title` is required; as a Date control it keeps the required signal.
    let html = form_for(&cs, "/posts", "post")
        .override_field("title", FieldControl::Date)
        .render()
        .into_string();
    assert!(html.contains(r#"type="date""#), "{html}");
    assert!(html.contains(r#"aria-required="true""#), "{html}");
}

#[cfg(feature = "maud")]
#[test]
fn form_for_file_field_sets_multipart() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .override_field("title", FieldControl::File)
        .render()
        .into_string();
    assert!(html.contains(r#"enctype="multipart/form-data""#), "{html}");
}

/// A multipart `PUT` form must carry the method-override hidden input,
/// the CSRF hidden input, AND the `enctype` in the *same* rendered output
/// — the multipart path flows through the same audited `form_tag_inner`
/// as every other form, so none of the three can drift apart.
#[cfg(feature = "maud")]
#[test]
fn form_for_multipart_put_emits_method_override_and_csrf_together() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts/1", "PUT")
        .csrf("tok456")
        .multipart()
        .render()
        .into_string();
    assert!(html.contains(r#"enctype="multipart/form-data""#), "{html}");
    assert!(html.contains(r#"method="post""#), "{html}");
    assert!(html.contains(r#"name="_method""#), "{html}");
    assert!(html.contains(r#"value="PUT""#), "{html}");
    assert!(html.contains(r#"name="_csrf""#), "{html}");
    assert!(html.contains(r#"value="tok456""#), "{html}");

    // The non-multipart sibling keeps the same combined contract.
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts/1", "PUT")
        .csrf("tok456")
        .render()
        .into_string();
    assert!(!html.contains("enctype"), "{html}");
    assert!(html.contains(r#"name="_method""#), "{html}");
    assert!(html.contains(r#"name="_csrf""#), "{html}");
}

/// `FieldControl::File` renders the same inline-error/ARIA/wrapper
/// skeleton as the changeset-aware helpers: `{field}-field` wrapper id,
/// `aria-invalid`/`aria-describedby`, a `role="alert"` error block, and
/// the required signal.
#[cfg(feature = "maud")]
#[test]
fn form_for_file_field_renders_errors_aria_and_required() {
    let mut errors = HashMap::new();
    errors.insert("title".to_string(), vec!["must be a PDF".to_string()]);
    let cs = Changeset::from_errors(blank_form_for_model(), errors);
    // `title` is required in the test model.
    let html = form_for(&cs, "/posts", "post")
        .override_field("title", FieldControl::File)
        .render()
        .into_string();
    assert!(html.contains(r#"type="file""#), "{html}");
    assert!(html.contains(r#"id="title-field""#), "{html}");
    assert!(html.contains(r#"aria-invalid="true""#), "{html}");
    assert!(html.contains(r#"aria-describedby="title-error""#), "{html}");
    assert!(html.contains(r#"role="alert""#), "{html}");
    assert!(html.contains("must be a PDF"), "{html}");
    assert!(html.contains(r#"aria-required="true""#), "{html}");
    assert!(html.contains("required"), "{html}");

    // Error-free, non-required file field: no required signal, no alert. `title`, the only
    // required field, is excluded so any `aria-required` could only come from the file arm.
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .exclude("title")
        .override_field("published", FieldControl::File)
        .render()
        .into_string();
    assert!(html.contains(r#"id="published-field""#), "{html}");
    assert!(html.contains(r#"aria-invalid="false""#), "{html}");
    assert!(!html.contains(r#"aria-required="true""#), "{html}");
}

/// Slice 3b (issue #1933): `render_form_control` routes the Textarea,
/// Checkbox, Select, and File arms through the typed `a11y` primitives
/// while preserving the `{field}-field` wrapper + `role="alert"` error
/// skeleton. This pins the two intentional accessibility improvements the
/// primitives introduce over the hand-written `*_input` helpers: (1) an
/// error-free control omits the old empty `aria-describedby=""` (an IDREF
/// referencing nothing), and (2) a visible-label checkbox emits the
/// `<input>` before its `<label for=…>` (the conventional checkbox layout;
/// the `for`/`id` association is unchanged).
#[cfg(feature = "maud")]
#[test]
fn form_for_routes_controls_through_a11y_primitives() {
    // Error-free controls drop the empty `aria-describedby=""` no-op.
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .exclude("views")
        .exclude("published")
        .override_field("title", FieldControl::Textarea)
        .render()
        .into_string();
    assert!(html.contains("<textarea"), "{html}");
    assert!(html.contains(r#"aria-invalid="false""#), "{html}");
    assert!(
        !html.contains(r#"aria-describedby="""#),
        "error-free textarea must not emit an empty aria-describedby: {html}"
    );

    // Checkbox: the visible label's `for`/`id` association is preserved and
    // the `<input>` precedes the `<label>`.
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .exclude("views")
        .exclude("title")
        .render()
        .into_string();
    assert!(html.contains(r#"type="checkbox""#), "{html}");
    assert!(html.contains(r#"<label for="published""#), "{html}");
    let input_idx = html
        .find(r#"type="checkbox""#)
        .expect("checkbox input missing");
    let label_idx = html
        .find(r#"<label for="published""#)
        .expect("checkbox label missing");
    assert!(
        input_idx < label_idx,
        "checkbox input must precede its label (conventional layout): {html}"
    );
    assert!(
        !html.contains(r#"aria-describedby="""#),
        "error-free checkbox must not emit an empty aria-describedby: {html}"
    );
}

/// Duplicate `.override_field`/`.override_label` calls on the same field
/// resolve last-wins (conventional builder semantics).
#[cfg(feature = "maud")]
#[test]
fn form_for_duplicate_overrides_last_wins() {
    let cs = Changeset::new(blank_form_for_model());
    let html = form_for(&cs, "/posts", "post")
        .override_field("title", FieldControl::Date)
        .override_field("title", FieldControl::Textarea)
        .override_label("title", "First")
        .override_label("title", "Second")
        .render()
        .into_string();
    assert!(html.contains("<textarea"), "{html}");
    assert!(!html.contains(r#"type="date""#), "{html}");
    assert!(html.contains("Second"), "{html}");
    assert!(!html.contains("First"), "{html}");
}

// ── ChangesetForm extractor (axum integration) ─────────────────

mod extractor_tests {
    use super::*;
    use axum::{Router, body::Body, routing::post};
    use tower::ServiceExt;

    #[derive(serde::Deserialize, validator::Validate)]
    struct TestForm {
        #[validate(length(min = 3))]
        name: String,
    }

    #[tokio::test]
    async fn valid_form_body_produces_valid_changeset() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!("valid={}", form.is_valid())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice"))
            .await
            .unwrap();
        assert_body(resp, "valid=true").await;
    }

    #[tokio::test]
    async fn invalid_form_body_produces_invalid_changeset() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!("valid={}", form.is_valid())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=ab"))
            .await
            .unwrap();
        assert_body(resp, "valid=false").await;
    }

    #[tokio::test]
    async fn invalid_form_exposes_field_errors() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            form.errors_for("name").join("|")
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=ab"))
            .await
            .unwrap();
        let body = body_text(resp).await;
        assert!(!body.is_empty(), "expected errors, got empty string");
    }

    #[tokio::test]
    async fn missing_required_field_returns_non_200() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!("valid={}", form.is_valid())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "other=value"))
            .await
            .unwrap();
        assert_ne!(resp.status(), axum::http::StatusCode::OK);
    }

    #[derive(serde::Deserialize, validator::Validate)]
    struct OptionalNumericForm {
        #[validate(length(min = 3))]
        name: String,
        age: Option<i32>,
    }

    #[tokio::test]
    async fn blank_optional_numeric_field_decodes_as_none_not_400() {
        // An empty number input submits `age=`, which is not a valid `i32`. The extractor
        // retries without the blank pair, so it decodes as `None`.
        async fn handler(form: ChangesetForm<OptionalNumericForm>) -> String {
            format!("valid={} age={:?}", form.is_valid(), form.data().age)
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&age="))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_body(resp, "valid=true age=None").await;
    }

    #[tokio::test]
    async fn filled_optional_numeric_field_still_decodes() {
        async fn handler(form: ChangesetForm<OptionalNumericForm>) -> String {
            format!("valid={} age={:?}", form.is_valid(), form.data().age)
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&age=30"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_body(resp, "valid=true age=Some(30)").await;
    }

    #[tokio::test]
    async fn garbage_numeric_field_still_fails_decode() {
        // The blank retry must not hide a non-blank undecodable value.
        async fn handler(_form: ChangesetForm<OptionalNumericForm>) -> String {
            "unreachable".to_string()
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&age=not-a-number"))
            .await
            .unwrap();
        assert_ne!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn blank_required_string_survives_alongside_blank_optional_numeric() {
        // With `name=&age=`, the retry drops only `age`: `name` reaches the Changeset as ""
        // so the length rule reports, rather than a decode failure hiding it.
        async fn handler(form: ChangesetForm<OptionalNumericForm>) -> String {
            format!(
                "valid={} name={:?} age={:?}",
                form.is_valid(),
                form.data().name,
                form.data().age
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=&age="))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_body(resp, "valid=false name=\"\" age=None").await;
    }

    #[derive(serde::Deserialize, validator::Validate)]
    struct CheckboxForm {
        #[serde(default)]
        published: bool,
    }

    #[tokio::test]
    async fn blank_defaulted_checkbox_field_decodes_to_its_default() {
        // Intended (see "Scope" on `decode_urlencoded_dropping_blank_optional_fields`): a
        // `#[serde(default)]` field submitted blank gets the default it would get if omitted.
        async fn handler(form: ChangesetForm<CheckboxForm>) -> String {
            format!("published={}", form.data().published)
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "published="))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_body(resp, "published=false").await;
    }

    #[derive(serde::Deserialize, validator::Validate)]
    struct RequiredBoolForm {
        #[allow(
            dead_code,
            reason = "decode is expected to fail before this is ever read"
        )]
        accepted_terms: bool,
    }

    #[tokio::test]
    async fn blank_required_field_without_default_still_fails_to_decode() {
        // The other side of "Scope" on `decode_urlencoded_dropping_blank_optional_fields`: a
        // field with no `Option` and no `#[serde(default)]` still fails when blank, since
        // dropping its key gives "missing field".
        async fn handler(_form: ChangesetForm<RequiredBoolForm>) -> String {
            "unreachable".to_string()
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "accepted_terms="))
            .await
            .unwrap();
        assert_ne!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn oversized_body_is_rejected_not_fully_buffered() {
        // `DefaultBodyLimit` (2 MB by default) still applies.
        async fn handler(_form: ChangesetForm<TestForm>) -> String {
            "unreachable".to_string()
        }
        let oversized = format!("name={}", "a".repeat(3 * 1024 * 1024));
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/test")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(Body::from(oversized))
            .unwrap();
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn wrong_content_type_is_rejected_not_decoded_anyway() {
        // `Bytes` ignores Content-Type, so the extractor checks it, as axum's `Form` does.
        async fn handler(_form: ChangesetForm<TestForm>) -> String {
            "unreachable".to_string()
        }
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/test")
            .header("Content-Type", "text/plain")
            .body(Body::from("name=Alice"))
            .unwrap();
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }

    #[tokio::test]
    async fn mixed_case_urlencoded_content_type_is_accepted() {
        // RFC 9110 8.3.1: media types are case-insensitive (issue #3267).
        async fn handler(_form: ChangesetForm<TestForm>) -> &'static str {
            "ok"
        }
        for ct in [
            "Application/X-WWW-Form-Urlencoded",
            "APPLICATION/X-WWW-FORM-URLENCODED; charset=UTF-8",
        ] {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/test")
                .header("Content-Type", ct)
                .body(Body::from("name=Alice"))
                .unwrap();
            let resp = Router::new()
                .route("/test", post(handler))
                .oneshot(req)
                .await
                .unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::OK, "{ct}");
        }
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn mixed_case_multipart_content_type_is_accepted() {
        async fn handler(_form: ChangesetForm<TestForm>) -> &'static str {
            "ok"
        }
        let mut req = multipart_req("/test", "name", "Alice");
        let ct = req.headers()["content-type"]
            .to_str()
            .unwrap()
            .replace("multipart/form-data", "Multipart/Form-Data");
        req.headers_mut()
            .insert("content-type", ct.parse().unwrap());
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn missing_content_type_is_rejected_not_decoded_anyway() {
        async fn handler(_form: ChangesetForm<TestForm>) -> String {
            "unreachable".to_string()
        }
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/test")
            .body(Body::from("name=Alice"))
            .unwrap();
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }

    #[tokio::test]
    async fn csrf_token_is_none_without_csrf_middleware() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            form.csrf_token().unwrap_or("none").to_string()
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice"))
            .await
            .unwrap();
        assert_body(resp, "none").await;
    }

    #[tokio::test]
    async fn csrf_token_captured_from_request_extensions() {
        // Insert `CsrfToken` as `CsrfLayer` would, then call `from_request` directly.
        use crate::security::CsrfToken;

        let mut req = axum::http::Request::builder()
            .method("POST")
            .uri("/test")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(Body::from("name=Alice"))
            .unwrap();
        req.extensions_mut()
            .insert(CsrfToken::new("secret-tok".to_string()));

        let form = ChangesetForm::<TestForm>::from_request(req, &())
            .await
            .expect("extraction should succeed");

        assert_eq!(form.csrf_token(), Some("secret-tok"));
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_form_decodes_text_fields() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!("valid={} name={}", form.is_valid(), form.data().name)
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_req("/test", "name", "Alice"))
            .await
            .unwrap();
        assert_body(resp, "valid=true name=Alice").await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_blank_optional_numeric_field_decodes_as_none_not_400() {
        async fn handler(form: ChangesetForm<OptionalNumericForm>) -> String {
            format!("valid={} age={:?}", form.is_valid(), form.data().age)
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_req_multi(
                "/test",
                &[("name", "Alice"), ("age", "")],
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_body(resp, "valid=true age=None").await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_form_validates_fields() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!("valid={}", form.is_valid())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_req("/test", "name", "ab"))
            .await
            .unwrap();
        assert_body(resp, "valid=false").await;
    }

    // ── Inline field validation (htmx partial response) ──

    #[derive(serde::Deserialize, validator::Validate, serde::Serialize)]
    struct InlineTestForm {
        #[validate(length(min = 3, message = "Name must be at least 3 characters"))]
        name: String,
    }

    #[cfg(feature = "maud")]
    #[tokio::test]
    async fn inline_valid_field_returns_field_partial_without_errors() {
        async fn handler(form: ChangesetForm<InlineTestForm>) -> maud::Markup {
            text_input_htmx(&form.changeset, "name", "Name", "/validate/name")
        }
        let resp = Router::new()
            .route("/validate/name", post(handler))
            .oneshot(urlencoded_req("/validate/name", "name=Alice"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = body_text(resp).await;
        assert!(body.contains(r#"aria-invalid="false""#), "{body}");
        assert!(!body.contains(r#"role="alert""#), "{body}");
        assert!(body.contains(r#"value="Alice""#), "{body}");
    }

    #[cfg(feature = "maud")]
    #[tokio::test]
    async fn inline_invalid_field_returns_field_partial_with_errors() {
        async fn handler(form: ChangesetForm<InlineTestForm>) -> maud::Markup {
            text_input_htmx(&form.changeset, "name", "Name", "/validate/name")
        }
        let resp = Router::new()
            .route("/validate/name", post(handler))
            .oneshot(urlencoded_req("/validate/name", "name=ab"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = body_text(resp).await;
        assert!(body.contains(r#"aria-invalid="true""#), "{body}");
        assert!(body.contains(r#"role="alert""#), "{body}");
        assert!(
            body.contains("Name must be at least 3 characters"),
            "{body}"
        );
        assert!(body.contains(r#"value="ab""#), "{body}");
    }

    #[cfg(feature = "maud")]
    #[tokio::test]
    async fn inline_invalid_field_partial_is_htmx_swappable() {
        async fn handler(form: ChangesetForm<InlineTestForm>) -> maud::Markup {
            text_input_htmx(&form.changeset, "name", "Name", "/validate/name")
        }
        let resp = Router::new()
            .route("/validate/name", post(handler))
            .oneshot(urlencoded_req("/validate/name", "name=ab"))
            .await
            .unwrap();
        let body = body_text(resp).await;
        // A stable wrapper id for `hx-swap="outerHTML"`.
        assert!(body.contains(r#"id="name-field""#), "{body}");
    }

    #[cfg(feature = "maud")]
    #[tokio::test]
    async fn full_form_submit_invalid_returns_422() {
        async fn handler(form: ChangesetForm<InlineTestForm>) -> impl IntoResponse {
            match form.into_valid() {
                Ok(_) => axum::http::StatusCode::OK.into_response(),
                Err(form) => (
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    text_input_htmx(&form.changeset, "name", "Name", "/validate/name"),
                )
                    .into_response(),
            }
        }
        let resp = Router::new()
            .route("/submit", post(handler))
            .oneshot(urlencoded_req("/submit", "name=ab"))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "full-form invalid submit must return 422"
        );
        let body = body_text(resp).await;
        assert!(
            body.contains("Name must be at least 3 characters"),
            "{body}"
        );
    }

    #[cfg(feature = "maud")]
    #[tokio::test]
    async fn full_form_submit_valid_returns_200() {
        async fn handler(form: ChangesetForm<InlineTestForm>) -> impl IntoResponse {
            match form.into_valid() {
                Ok(_) => axum::http::StatusCode::OK.into_response(),
                Err(form) => (
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    text_input_htmx(&form.changeset, "name", "Name", "/validate/name"),
                )
                    .into_response(),
            }
        }
        let resp = Router::new()
            .route("/submit", post(handler))
            .oneshot(urlencoded_req("/submit", "name=Alice"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    // ── #2423: an embedded NUL byte is a field error, not a 500 ───

    #[derive(serde::Deserialize, serde::Serialize, validator::Validate)]
    struct NulTestForm {
        #[validate(length(min = 3))]
        name: String,
        #[serde(default)]
        body: String,
    }

    /// The shape from issue #2423: a free-text field carrying `%00`
    /// decodes cleanly and satisfies every `#[validate(...)]` rule, so it
    /// used to reach Postgres raw and come back as an unhandled 500. It is
    /// now one ordinary field error on the changeset, which the handler
    /// re-renders inline like any other rejected submission.
    #[tokio::test]
    async fn nul_byte_in_text_field_is_a_field_error() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!(
                "valid={} body_errors={}",
                form.is_valid(),
                form.errors_for("body").join("|")
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&body=before%00after"))
            .await
            .unwrap();
        assert_body(
            resp,
            &format!("valid=false body_errors={NUL_CHARACTER_FIELD_ERROR}"),
        )
        .await;
    }

    /// The retained value is the author's text minus the NUL: the
    /// re-rendered form keeps their work (the `ChangesetForm` round-trip
    /// contract) without echoing a raw `0x00` back into the HTML.
    #[tokio::test]
    async fn nul_byte_is_stripped_from_the_redisplayed_value() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            form.into_changeset()
                .field_value("body")
                .unwrap_or_default()
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&body=before%00after"))
            .await
            .unwrap();
        assert_body(resp, "beforeafter").await;
    }

    /// Only the field that actually carried the byte is flagged.
    #[tokio::test]
    async fn nul_byte_flags_only_the_offending_field() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!(
                "name={} body={}",
                form.errors_for("name").len(),
                form.errors_for("body").len()
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&body=a%00b"))
            .await
            .unwrap();
        assert_body(resp, "name=0 body=1").await;
    }

    /// No false positives: an ordinary submission is untouched.
    #[tokio::test]
    async fn form_without_nul_is_unaffected() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("valid={} body={}", form.is_valid(), form.data().body)
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&body=plain"))
            .await
            .unwrap();
        assert_body(resp, "valid=true body=plain").await;
    }

    /// Framework plumbing fields carry no renderable error key, so a NUL
    /// in one is cleaned but not reported — same reasoning as `_csrf`.
    #[tokio::test]
    async fn nul_byte_in_the_method_override_is_not_a_form_error() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("valid={} errors={}", form.is_valid(), form.errors().len())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req(
                "/test",
                "_method=PA%00TCH&name=Alice&body=ok",
            ))
            .await
            .unwrap();
        assert_body(resp, "valid=true errors=0").await;
    }

    /// A scaffolded flat form posts the submit token as a hidden field, so
    /// its name has to be exempt here too — the nested extractor already
    /// exempted it, and the flat one must not diverge.
    #[tokio::test]
    async fn nul_byte_in_the_submit_token_is_not_a_form_error() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("valid={} errors={}", form.is_valid(), form.errors().len())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req(
                "/test",
                "_submit_token=to%00ken&name=Alice&body=ok",
            ))
            .await
            .unwrap();
        assert_body(resp, "valid=true errors=0").await;
    }

    /// The exemption follows the *configured* field name, not just the
    /// default, so renaming `security.csrf.form_field` does not reintroduce
    /// an unrenderable error.
    #[tokio::test]
    async fn nul_byte_in_a_renamed_csrf_field_is_not_a_form_error() {
        let mut req = urlencoded_req("/test", "authenticity=to%00ken&name=Alice&body=ok");
        req.extensions_mut()
            .insert(crate::security::csrf::CsrfFormField(
                "authenticity".to_owned(),
            ));

        let form = ChangesetForm::<NulTestForm>::from_request(req, &())
            .await
            .expect("extraction should succeed");
        assert!(form.is_valid(), "errors: {:?}", form.errors());
    }

    /// A submitted name that is not a field of `T` is normally ignored, but
    /// a NUL in one is still reported — under that name. Documented in
    /// `docs/guide/forms.md`; pinned here so the choice is deliberate
    /// rather than incidental.
    #[tokio::test]
    async fn nul_byte_in_an_unknown_key_is_reported_under_that_key() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!(
                "valid={} unknown={}",
                form.is_valid(),
                form.errors_for("return_to").len()
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req(
                "/test",
                "return_to=a%00b&name=Alice&body=ok",
            ))
            .await
            .unwrap();
        assert_body(resp, "valid=false unknown=1").await;
    }

    /// A key submitted more than once contributes one message, not one per
    /// occurrence. Repeating a key that *is* a single-value field of `T` is a
    /// hard repeated-field decode failure (a 422 before
    /// any of this runs), so the case that actually reaches the sweep is a
    /// repeated key `T` does not declare — which is also the shape that
    /// makes the dedupe load-bearing, since an unbounded body can repeat a
    /// key arbitrarily many times.
    #[tokio::test]
    async fn a_repeated_key_reports_once() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("errors={}", form.errors_for("return_to").len())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req(
                "/test",
                "name=Alice&body=ok&return_to=a%00a&return_to=b%00b&return_to=c%00c",
            ))
            .await
            .unwrap();
        assert_body(resp, "errors=1").await;
    }

    /// Keys are deliberately never cleaned. Stripping a NUL out of a key
    /// would rename it — potentially onto a real field of `T` — inventing a
    /// submission the client never made.
    #[tokio::test]
    async fn a_nul_in_a_key_never_renames_it_onto_a_real_field() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("valid={} body={:?}", form.is_valid(), form.data().body)
        }
        // `bod y` must NOT become `body`.
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&bod%00y=injected"))
            .await
            .unwrap();
        assert_body(resp, r#"valid=true body="""#).await;
    }

    /// A NUL in a *rule-violating* field adds to that field's messages
    /// rather than replacing the validator's own.
    #[tokio::test]
    async fn nul_byte_error_is_appended_to_existing_field_errors() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            let errs = form.errors_for("name");
            format!(
                "count={} has_nul={}",
                errs.len(),
                errs.iter().any(|e| e == NUL_CHARACTER_FIELD_ERROR)
            )
        }
        // "a\0b" is 2 characters after stripping, so `length(min = 3)`
        // fails as well.
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=a%00b&body="))
            .await
            .unwrap();
        assert_body(resp, "count=2 has_nul=true").await;
    }

    /// The CSRF token is transport plumbing, not a form field: a NUL there
    /// must not surface as a validation error on a name no template
    /// renders (which would make the form permanently, invisibly invalid).
    /// CSRF verification itself still rejects the mangled token upstream.
    #[tokio::test]
    async fn nul_byte_in_the_csrf_field_is_not_a_form_error() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("valid={} errors={}", form.is_valid(), form.errors().len())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "_csrf=to%00ken&name=Alice&body=ok"))
            .await
            .unwrap();
        assert_body(resp, "valid=true errors=0").await;
    }

    /// The multipart blank-optional retry re-deserializes from a filtered
    /// pair set; the NUL report must survive that second attempt rather
    /// than being dropped with the blank field.
    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_nul_report_survives_the_blank_optional_retry() {
        async fn handler(form: ChangesetForm<OptionalNumericForm>) -> String {
            format!(
                "age={:?} name_errors={}",
                form.data().age,
                form.errors_for("name").len()
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_req_multi(
                "/test",
                // The blank `age` forces the retry path; the NUL is on
                // `name`, which the retry keeps.
                &[("name", "Ali\u{0}ce"), ("age", "")],
            ))
            .await
            .unwrap();
        assert_body(resp, "age=None name_errors=1").await;
    }

    /// A file part is binary by definition, so it is never swept and never
    /// blocks the submission.
    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_file_part_carrying_a_nul_is_untouched() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!("valid={} errors={}", form.is_valid(), form.errors().len())
        }
        let boundary = "----FormBoundary7MA4YWxkTrZu0gW";
        let body = format!(
            "--{boundary}\r\n\
                 Content-Disposition: form-data; name=\"name\"\r\n\r\n\
                 Alice\r\n\
                 --{boundary}\r\n\
                 Content-Disposition: form-data; name=\"avatar\"; filename=\"a.bin\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n\
                 bin\u{0}ary\r\n\
                 --{boundary}--\r\n"
        );
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/test")
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();

        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_body(resp, "valid=true errors=0").await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_nul_byte_in_text_field_is_a_field_error() {
        async fn handler(form: ChangesetForm<NulTestForm>) -> String {
            format!(
                "valid={} body_errors={} body={}",
                form.is_valid(),
                form.errors_for("body").len(),
                form.data().body
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_req_multi(
                "/test",
                &[("name", "Alice"), ("body", "before\u{0}after")],
            ))
            .await
            .unwrap();
        assert_body(resp, "valid=false body_errors=1 body=beforeafter").await;
    }

    // ── Repeated keys and file parts (issue #3394) ─────────────

    #[derive(serde::Deserialize, validator::Validate)]
    struct TagsForm {
        #[validate(length(min = 1))]
        name: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        ids: Vec<i64>,
    }

    async fn tags_handler(form: ChangesetForm<TagsForm>) -> String {
        format!(
            "name={} tags={:?} ids={:?}",
            form.data().name,
            form.data().tags,
            form.data().ids
        )
    }

    #[tokio::test]
    async fn urlencoded_repeated_keys_reach_vec_fields() {
        let resp = Router::new()
            .route("/test", post(tags_handler))
            .oneshot(urlencoded_req(
                "/test",
                "name=Ann&tags=a&tags=b%20c&ids=1&ids=2",
            ))
            .await
            .unwrap();
        assert_body(resp, r#"name=Ann tags=["a", "b c"] ids=[1, 2]"#).await;
    }

    #[tokio::test]
    async fn urlencoded_repeated_scalar_is_422_naming_the_field() {
        let resp = Router::new()
            .route("/test", post(tags_handler))
            .oneshot(urlencoded_req("/test", "name=a&name=b"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body_text(resp).await.contains("`name`"));
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_repeated_keys_reach_vec_fields() {
        let resp = Router::new()
            .route("/test", post(tags_handler))
            .oneshot(multipart_req_multi(
                "/test",
                &[("name", "Ann"), ("tags", "a"), ("tags", "b"), ("ids", "9")],
            ))
            .await
            .unwrap();
        assert_body(resp, r#"name=Ann tags=["a", "b"] ids=[9]"#).await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_file_field_reaches_the_form() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            let file = form.file("avatar").expect("file part must reach the form");
            format!(
                "valid={} field={} name={} type={:?} bytes={:?}",
                form.is_valid(),
                file.field(),
                file.file_name(),
                file.content_type(),
                std::str::from_utf8(file.bytes()).unwrap()
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_parts_req(
                "/test",
                &[
                    Part::text("name", "Alice"),
                    Part::file("avatar", "me.txt", "text/plain", b"hello"),
                ],
            ))
            .await
            .unwrap();
        assert_body(
            resp,
            r#"valid=true field=avatar name=me.txt type=Some("text/plain") bytes="hello""#,
        )
        .await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_files_under_one_name_all_reach_the_form() {
        async fn handler(mut form: ChangesetForm<TestForm>) -> String {
            let names: Vec<String> = form
                .files("photos")
                .map(|f| f.file_name().to_owned())
                .collect();
            let taken = form.take_files();
            format!(
                "{names:?} taken={} left={}",
                taken.len(),
                form.files("photos").count()
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_parts_req(
                "/test",
                &[
                    Part::text("name", "Alice"),
                    Part::file("photos", "a.txt", "text/plain", b"a"),
                    Part::file("photos", "b.txt", "text/plain", b"b"),
                ],
            ))
            .await
            .unwrap();
        assert_body(resp, r#"["a.txt", "b.txt"] taken=2 left=0"#).await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_empty_optional_file_input_is_skipped() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!(
                "valid={} file={}",
                form.is_valid(),
                form.file("avatar").is_some()
            )
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(multipart_parts_req(
                "/test",
                &[
                    Part::text("name", "Alice"),
                    Part::file("avatar", "", "application/octet-stream", b""),
                ],
            ))
            .await
            .unwrap();
        assert_body(resp, "valid=true file=false").await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_file_obeys_the_upload_mime_allow_list() {
        async fn handler(_form: ChangesetForm<TestForm>) -> &'static str {
            "accepted"
        }
        let mut req = multipart_parts_req(
            "/test",
            &[
                Part::text("name", "Alice"),
                Part::file("avatar", "x.html", "image/png", b"<script>1</script>"),
            ],
        );
        req.extensions_mut()
            .insert(crate::security::config::UploadConfig {
                allowed_mime_types: vec!["image/png".to_owned()],
                ..Default::default()
            });
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_file_obeys_the_upload_size_cap() {
        async fn handler(_form: ChangesetForm<TestForm>) -> &'static str {
            "accepted"
        }
        let mut req = multipart_parts_req(
            "/test",
            &[
                Part::text("name", "Alice"),
                Part::file("avatar", "big.txt", "text/plain", &[b'x'; 64]),
            ],
        );
        req.extensions_mut()
            .insert(crate::security::config::UploadConfig {
                max_file_size_bytes: 16,
                ..Default::default()
            });
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_empty_optional_file_input_is_skipped_under_a_mime_policy() {
        #[derive(serde::Deserialize, validator::Validate)]
        #[serde(deny_unknown_fields)]
        struct Strict {
            name: String,
        }
        async fn handler(form: ChangesetForm<Strict>) -> String {
            format!(
                "{} file={}",
                form.data().name,
                form.file("avatar").is_some()
            )
        }
        let mut req = multipart_parts_req(
            "/test",
            &[
                Part::text("name", "Alice"),
                Part::file("avatar", "", "application/octet-stream", b""),
            ],
        );
        req.extensions_mut()
            .insert(crate::security::config::UploadConfig {
                allowed_mime_types: vec!["image/png".to_owned()],
                ..Default::default()
            });
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(req)
            .await
            .unwrap();
        assert_body(resp, "Alice file=false").await;
    }

    #[cfg(feature = "multipart")]
    #[tokio::test]
    async fn multipart_keeps_a_tighter_route_body_limit() {
        async fn handler(_form: ChangesetForm<TestForm>) -> &'static str {
            "accepted"
        }
        let req = multipart_parts_req(
            "/test",
            &[
                Part::text("name", "Alice"),
                Part::file("avatar", "big.txt", "text/plain", &[b'x'; 4096]),
            ],
        );
        let resp = Router::new()
            .route("/test", post(handler))
            .layer(axum::extract::DefaultBodyLimit::max(1024))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn urlencoded_form_has_no_files() {
        async fn handler(form: ChangesetForm<TestForm>) -> String {
            format!("{}", form.files("avatar").count())
        }
        let resp = Router::new()
            .route("/test", post(handler))
            .oneshot(urlencoded_req("/test", "name=Alice&avatar=x"))
            .await
            .unwrap();
        assert_body(resp, "0").await;
    }

    // ── Helpers ────────────────────────────────────────────────

    /// One part of a hand-built multipart body.
    #[cfg(feature = "multipart")]
    struct Part<'a> {
        name: &'a str,
        file: Option<(&'a str, &'a str)>,
        value: &'a [u8],
    }

    #[cfg(feature = "multipart")]
    impl<'a> Part<'a> {
        const fn text(name: &'a str, value: &'a str) -> Self {
            Self {
                name,
                file: None,
                value: value.as_bytes(),
            }
        }

        const fn file(
            name: &'a str,
            file_name: &'a str,
            content_type: &'a str,
            value: &'a [u8],
        ) -> Self {
            Self {
                name,
                file: Some((file_name, content_type)),
                value,
            }
        }
    }

    #[cfg(feature = "multipart")]
    fn multipart_parts_req(uri: &str, parts: &[Part<'_>]) -> axum::http::Request<Body> {
        let boundary = "----FormBoundary7MA4YWxkTrZu0gW";
        let mut body: Vec<u8> = Vec::new();
        for part in parts {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            match part.file {
                Some((file_name, content_type)) => body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"; filename=\"{file_name}\"\r\n\
                             Content-Type: {content_type}\r\n\r\n",
                        part.name
                    )
                    .as_bytes(),
                ),
                None => body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
                        part.name
                    )
                    .as_bytes(),
                ),
            }
            body.extend_from_slice(part.value);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    fn urlencoded_req(uri: &str, body: &'static str) -> axum::http::Request<Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap()
    }

    #[cfg(feature = "multipart")]
    fn multipart_req(uri: &str, field: &str, value: &str) -> axum::http::Request<Body> {
        multipart_req_multi(uri, &[(field, value)])
    }

    #[cfg(feature = "multipart")]
    fn multipart_req_multi(uri: &str, fields: &[(&str, &str)]) -> axum::http::Request<Body> {
        use std::fmt::Write as _;

        let boundary = "----FormBoundary7MA4YWxkTrZu0gW";
        let mut body = String::new();
        for (field, value) in fields {
            let _ = write!(
                body,
                "--{boundary}\r\n\
                     Content-Disposition: form-data; name=\"{field}\"\r\n\r\n\
                     {value}\r\n"
            );
        }
        let _ = write!(body, "--{boundary}--\r\n");
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    async fn body_text(resp: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn assert_body(resp: axum::response::Response, expected: &str) {
        assert_eq!(body_text(resp).await, expected);
    }
}
