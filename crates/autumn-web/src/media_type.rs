//! Case-insensitive media-type matching (RFC 9110 §8.3.1).

/// Return `true` when `content_type` names the media type `essence`.
///
/// Type and subtype ignore ASCII case. Parameters (`; charset=…`) and leading
/// white space are ignored.
pub fn is_media_type(content_type: &str, essence: &str) -> bool {
    content_type
        .trim_start()
        .split(';')
        .next()
        .is_some_and(|ty| ty.trim_end().eq_ignore_ascii_case(essence))
}

/// Return `true` when a form extractor can read a body of this `content_type`
/// as `application/x-www-form-urlencoded`.
///
/// A guard that must see every form uses this, not [`is_media_type`]. axum's
/// `Form` and `RawForm` accept each value that *starts with* the media type,
/// so they also read `application/x-www-form-urlencoded-x`. A guard that
/// matches the exact type lets that request through unchecked.
pub fn may_be_read_as_urlencoded(content_type: &str) -> bool {
    const FORM: &str = "application/x-www-form-urlencoded";
    content_type
        .trim_start()
        .get(..FORM.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(FORM))
}

#[cfg(test)]
mod tests {
    use super::{is_media_type, may_be_read_as_urlencoded};

    const FORM: &str = "application/x-www-form-urlencoded";

    #[test]
    fn matches_any_case() {
        for ct in [
            FORM,
            "Application/X-WWW-Form-Urlencoded",
            "APPLICATION/X-WWW-FORM-URLENCODED; charset=UTF-8",
        ] {
            assert!(is_media_type(ct, FORM), "{ct}");
        }
    }

    #[test]
    fn ignores_parameters_and_leading_space() {
        assert!(is_media_type(
            "  application/x-www-form-urlencoded;charset=utf-8",
            FORM
        ));
        assert!(is_media_type(
            "application/x-www-form-urlencoded ; a=b",
            FORM
        ));
    }

    #[test]
    fn rejects_other_types() {
        for ct in [
            "",
            "text/plain",
            "application/json",
            "application/x-www-form-urlencoded-evil",
            "xapplication/x-www-form-urlencoded",
        ] {
            assert!(!is_media_type(ct, FORM), "{ct}");
        }
    }

    /// Every type that a form extractor accepts is one that a guard covers.
    #[tokio::test]
    async fn a_guard_covers_what_the_form_extractors_accept() {
        use axum::extract::{FromRequest as _, RawForm, Request};

        for (ct, read_as_form) in [
            (FORM, true),
            ("application/x-www-form-urlencoded; charset=utf-8", true),
            ("application/x-www-form-urlencoded-evil", true),
            ("application/x-www-form-urlencoded, text/plain", true),
            ("application/x-www-form-urlencoded/json", true),
            // Only `ChangesetForm` accepts these; axum's match is case-sensitive.
            ("Application/X-WWW-Form-Urlencoded", true),
            ("  application/x-www-form-urlencoded", true),
            ("", false),
            ("application/x-www-form-urlencode", false),
            ("application/json", false),
            ("xapplication/x-www-form-urlencoded", false),
            ("multipart/form-data; boundary=x", false),
        ] {
            assert_eq!(may_be_read_as_urlencoded(ct), read_as_form, "{ct:?}");

            let request = Request::post("/")
                .header("content-type", ct)
                .body(axum::body::Body::from("a=b"))
                .expect("a request");
            let axum_reads_it = RawForm::from_request(request, &()).await.is_ok();
            assert!(read_as_form || !axum_reads_it, "axum reads {ct:?}");
            assert!(read_as_form || !is_media_type(ct, FORM), "{ct:?}");
        }
    }
}
