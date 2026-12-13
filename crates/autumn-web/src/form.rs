//! Changeset-style form helpers with validation and Maud rendering.
//!
//! See the [forms, validation and normalization guide](https://github.com/autumn-foundation/autumn/blob/trunk/docs/guide/forms.md)
//! for the narrative version of everything below.
//!
//! # Overview
//!
//! [`Changeset<T>`] captures submitted form values together with per-field
//! validation errors, enabling the create/edit/validate-failure round-trip
//! in a single route handler — no manual flash-carrying, no conditional
//! error-threading.
//!
//! [`ChangesetForm<T>`] is the **default server-rendered HTML form validation
//! path** for any `T: DeserializeOwned + Serialize + Validate`.  It is the
//! axum extractor that decodes the request body (URL-encoded **or**
//! multipart), runs [`validator::Validate`], captures the CSRF token, and
//! hands the handler a ready-to-use changeset — CSRF is emitted
//! automatically when you call [`ChangesetForm::form_tag`].
//!
//! # htmx inline field validation
//!
//! Use [`text_input_htmx`] to wire up per-field inline validation with htmx.
//! The rendered input POSTs to a validation endpoint when its value changes,
//! and htmx swaps the returned field wrapper in place with `outerHTML`.
//!
//! A minimal inline-validation endpoint:
//!
//! ```rust,ignore
//! #[post("/users/validate/email")]
//! async fn validate_email(form: ChangesetForm<UserForm>) -> Markup {
//!     text_input_htmx(&form.changeset, "email", "Email", "/users/validate/email")
//! }
//! ```
//!
//! No-JavaScript fallback is automatic: when htmx is absent the browser
//! falls through to the standard full-form `POST` handler, which returns
//! 422 with inline errors via the same `text_input_htmx` partial.
//!
//! # Model vs custom form structs
//!
//! ## Pattern A — `NewModel` direct
//!
//! When the model struct already has `#[derive(Validate)]` and the form
//! shape matches, use `ChangesetForm<NewModel>` directly:
//!
//! ```rust,ignore
//! #[post("/todos")]
//! async fn create(db: Db, form: ChangesetForm<NewTodo>) -> impl IntoResponse {
//!     match form.into_valid() {
//!         Ok(new_todo) => { /* insert new_todo directly */ }
//!         Err(form) => (StatusCode::UNPROCESSABLE_ENTITY, render(&form)).into_response(),
//!     }
//! }
//! ```
//!
//! ## Pattern B — Custom workflow struct
//!
//! Define a separate form struct when the form needs extra fields (e.g.
//! `confirm_password`), different validation rules, or UI-specific derives.
//! Convert to the model type on successful validation:
//!
//! ```rust,ignore
//! #[post("/users")]
//! async fn create_user(form: ChangesetForm<RegistrationForm>) -> impl IntoResponse {
//!     match form.into_valid() {
//!         Ok(f) => { let user = NewUser::from(f); /* persist */ }
//!         Err(form) => (StatusCode::UNPROCESSABLE_ENTITY, render(&form)).into_response(),
//!     }
//! }
//! ```
//!
//! # Framework comparison
//!
//! | Framework | Changeset type | Rendering helper |
//! |-----------|---------------|-----------------|
//! | Phoenix (Elixir) | `Ecto.Changeset` | `<.input field={@form[:name]} />` |
//! | Rails (Ruby) | `errors[:field]` | `f.text_field :name` |
//! | Django (Python) | `forms.Form` | `{{ form.name.errors }}` |
//! | Autumn (Rust) | `Changeset<T>` | `form.text_input("name", "Name")` |
//!
//! # Happy-path + validation-failure in ≤ 40 `LoC`
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//! use autumn_web::form::{ChangesetForm, Changeset, submit_button};
//! use serde::{Deserialize, Serialize};
//! use validator::Validate;
//! use axum::{http::StatusCode, response::IntoResponse};
//!
//! #[derive(Deserialize, Serialize, Validate)]
//! struct GreetForm {
//!     #[validate(length(min = 3, message = "Name must be at least 3 characters"))]
//!     name: String,
//!     #[validate(email(message = "Must be a valid email address"))]
//!     email: String,
//! }
//!
//! fn greet_form_partial(form: &ChangesetForm<GreetForm>, action: &str) -> Markup {
//!     form.form_tag(action, "post", html! {
//!         (form.text_input("name", "Full name"))
//!         (form.text_input("email", "Email"))
//!         (form.submit_button("Submit"))
//!     })
//! }
//!
//! #[get("/greet/new")]
//! async fn new_greet(csrf: CsrfToken) -> Markup {
//!     let blank = ChangesetForm::blank(GreetForm { name: String::new(), email: String::new() },
//!                                     csrf.token());
//!     greet_form_partial(&blank, "/greet")
//! }
//!
//! #[post("/greet")]
//! async fn create_greet(form: ChangesetForm<GreetForm>) -> impl IntoResponse {
//!     match form.into_valid() {
//!         Ok(f) => html! { p { "Hello, " (f.name) "!" } }.into_response(),
//!         Err(form) => (StatusCode::UNPROCESSABLE_ENTITY,
//!                       greet_form_partial(&form, "/greet")).into_response(),
//!     }
//! }
//! ```
//!
//! # CSRF
//!
//! The CSRF token is captured automatically by the [`ChangesetForm`] extractor
//! from the request extensions set by [`crate::security::CsrfLayer`].
//! Calling [`ChangesetForm::form_tag`] emits the hidden `_csrf` input with no
//! additional developer action in POST handlers.
//!
//! For GET handlers (new/edit forms), construct the form context via
//! [`ChangesetForm::blank`], passing `csrf.token()` from a [`crate::security::CsrfToken`]
//! extractor — the only extra line needed is the parameter itself.
//!
//! # Multipart
//!
//! When the `multipart` feature is enabled, [`ChangesetForm`] also decodes
//! `multipart/form-data` bodies. Text parts decode into `T`. File parts go to
//! [`ChangesetForm::file`], [`ChangesetForm::files`] and
//! [`ChangesetForm::take_files`], under the `security.upload` policy.
//!
//! # Repeated keys
//!
//! A repeated key (`tags=a&tags=b`) fills a `Vec<T>`, `HashSet<T>` or
//! `Option<Vec<T>>` field. On a single-value field it is a 422. See
//! [`from_urlencoded`] for the full rules.
//!
//! # Non-htmx fallback
//!
//! When JavaScript is disabled htmx falls back to a standard form POST.
//! The handler pattern above still works: browsers display the 422 page
//! inline.  For a redirect-after-post pattern, serialise `cs.errors()` into
//! the flash store and redirect; restore on the next GET.

// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

#[cfg(test)]
use std::collections::HashMap;

#[cfg(test)]
use axum::extract::FromRequest;
#[cfg(test)]
use axum::response::IntoResponse;
#[cfg(test)]
use serde::Serialize;

mod basic_inputs;
mod changeset;
mod changeset_form;
mod custom_controls;
mod datetime;
mod decode;
mod field_options;
mod field_render;
mod form_for;
mod helpers;
mod into_changeset;
mod multipart;
mod native_inputs;
mod nul_bytes;
mod rich_text;
mod select;
mod tags;
mod text_inputs;

#[cfg(feature = "maud")]
pub(crate) use self::custom_controls::widget_element;
#[cfg(feature = "nested-form")]
pub(crate) use self::decode::decode_urlencoded_dropping_blank_optional_fields;
#[cfg(all(feature = "maud", feature = "nested-form"))]
pub(crate) use self::field_options::FieldKind;
#[cfg(all(feature = "maud", feature = "nested-form"))]
pub(crate) use self::field_options::FieldSpec;
#[cfg(all(feature = "maud", feature = "nested-form"))]
pub(crate) use self::field_render::render_field;
#[cfg(feature = "nested-form")]
pub(crate) use self::helpers::validation_errors_to_map;
#[cfg(feature = "nested-form")]
pub(crate) use self::nul_bytes::is_plumbing_field;
#[cfg(feature = "nested-form")]
pub(crate) use self::nul_bytes::nul_field_message;
#[cfg(feature = "nested-form")]
pub(crate) use self::nul_bytes::strip_nul_from_pairs;
#[cfg(all(feature = "maud", feature = "nested-form"))]
pub(crate) use self::tags::form_tag_inner;

#[cfg(feature = "maud")]
pub use self::basic_inputs::{
    checkbox_input, checkbox_input_with, number_input, number_input_with, required_checkbox_input,
    required_number_input, required_text_input,
};
pub use self::changeset::Changeset;
pub use self::changeset_form::ChangesetForm;
#[cfg(feature = "maud")]
pub use self::custom_controls::{CustomControl, FieldContext, FieldRenderer, custom_input_with};
#[cfg(feature = "maud")]
pub use self::datetime::{
    date_input, date_input_with, datetime_input, datetime_input_with, required_date_input,
    required_datetime_input,
};
pub use self::datetime::{
    deserialize_datetime_local_local, deserialize_datetime_local_local_option,
    deserialize_datetime_local_utc, deserialize_datetime_local_utc_option,
    deserialize_naive_datetime_local, deserialize_naive_datetime_local_option,
};
#[cfg(fuzzing)]
pub use self::decode::__fuzz_decode_urlencoded;
pub use self::decode::{FormDecodeError, from_urlencoded};
#[cfg(feature = "maud")]
pub use self::field_options::FieldOptions;
pub use self::form_for::{FieldControl, FormField, FormModel, OtpFormat};
#[cfg(feature = "maud")]
pub use self::form_for::{FormFor, form_for};
pub use self::into_changeset::IntoChangeset;
pub use self::multipart::FormFile;
#[cfg(feature = "maud")]
pub use self::native_inputs::{
    aria_live_region, checkbox_group, checkbox_group_with, color_input, color_input_with,
    hidden_input, hidden_input_with, month_input, month_input_with, radio_group, radio_group_with,
    range_input, range_input_with, required_month_input, required_radio_group,
    required_segmented_control, required_switch_input, required_time_input, segmented_control,
    segmented_control_with, skip_link, switch_input, switch_input_with, time_input,
    time_input_with,
};
pub use self::nul_bytes::{NUL_CHARACTER_FIELD_ERROR, NUL_CHARACTER_MESSAGE_KEY};
#[cfg(feature = "maud")]
pub use self::rich_text::{
    RichTextLabels, required_rich_text_area, required_rich_text_area_htmx,
    required_rich_text_area_htmx_with_labels, required_rich_text_area_htmx_with_token_field,
    required_rich_text_area_htmx_with_token_field_with_labels, required_rich_text_area_with_labels,
    rich_text_area, rich_text_area_htmx, rich_text_area_htmx_with, rich_text_area_htmx_with_labels,
    rich_text_area_htmx_with_token_field, rich_text_area_htmx_with_token_field_with_labels,
    rich_text_area_with, rich_text_area_with_labels,
};
#[cfg(feature = "maud")]
pub use self::select::{
    grouped_select_input, grouped_select_input_with, required_grouped_select_input,
    required_select_input, select_input, select_input_with,
};
#[cfg(feature = "maud")]
pub use self::tags::form_tag;
#[cfg(feature = "maud")]
pub use self::tags::method_input;
pub use self::text_inputs::field_from_urlencoded;
#[cfg(feature = "maud")]
pub use self::text_inputs::{
    otp_input, otp_input_with, password_input, password_input_with, required_otp_input,
    required_password_input, required_text_input_htmx, required_text_input_htmx_with_token_field,
    required_textarea_input, submit_button, text_input, text_input_htmx, text_input_htmx_with,
    text_input_htmx_with_token_field, text_input_with, textarea_input, textarea_input_with,
};
// `native_input_helpers!` in `native_inputs.rs` writes these.
#[cfg(feature = "maud")]
pub use self::native_inputs::{
    email_input, email_input_with, required_email_input, required_tel_input, required_url_input,
    tel_input, tel_input_with, url_input, url_input_with,
};
#[cfg(test)]
mod tests;

// ── Custom control tests (issue #3400) ─────────────────────────────

#[cfg(all(test, feature = "maud"))]
mod custom_control_tests;
