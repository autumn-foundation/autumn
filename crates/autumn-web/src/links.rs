//! `link_to` / `button_to`: safe, method-aware link helpers (issue #1138).
//!
//! The helpers are in [`autumn_ui::links`]. This module re-exports them.
//! The method is a string or an [`http::Method`]. The CSRF token comes from
//! [`CsrfToken::token()`](crate::security::CsrfToken::token), and a hidden
//! `_method` field goes to the
//! [`MethodOverrideLayer`](crate::middleware::MethodOverrideLayer).
//!
//! For a form with fields, use [`crate::form::form_tag`] or
//! [`ChangesetForm::form_tag`](crate::form::ChangesetForm::form_tag).

#[cfg(feature = "maud")]
pub use autumn_ui::links::{
    ButtonToOptions, LinkToOptions, button_to, button_to_with, link_to, link_to_with,
};

#[cfg(all(test, feature = "maud"))]
mod tests {
    use super::*;
    use http::Method;

    #[test]
    fn button_to_takes_an_http_method() {
        let html = button_to("Delete", "/posts/42", Method::DELETE, "tok").into_string();
        assert!(html.contains(r#"name="_method" value="DELETE""#), "{html}");
        let html = button_to_with(
            "Go",
            "/search",
            &Method::GET,
            "tok",
            &ButtonToOptions::new(),
        )
        .into_string();
        assert!(html.contains(r#"method="get""#), "{html}");
    }
}
