//! The `ChangesetForm<T>` extractor.

use axum::extract::{FromRequest, Request};
#[cfg(feature = "maud")]
use serde::Serialize;

use super::changeset::Changeset;
use super::decode::decode_form_body;
use super::into_changeset::IntoChangeset;
use super::multipart::FormFile;
use super::nul_bytes::{PLUMBING_FIELDS, nul_field_message};
#[cfg(feature = "maud")]
use super::rich_text::{
    RichTextLabels, rich_text_area, rich_text_area_htmx, rich_text_area_htmx_with_labels,
    rich_text_area_htmx_with_token_field, rich_text_area_htmx_with_token_field_with_labels,
    rich_text_area_with_labels,
};
#[cfg(feature = "maud")]
use super::tags::form_tag_inner;
#[cfg(feature = "maud")]
use super::text_inputs::{
    submit_button, text_input, text_input_htmx, text_input_htmx_with_token_field,
};

// ── ChangesetForm<T> ───────────────────────────────────────────────

/// Axum extractor that decodes a form body, runs validation, and captures the
/// CSRF token — all in one step.
///
/// Supports both `application/x-www-form-urlencoded` (always) and
/// `multipart/form-data` (when the `multipart` feature is enabled).
///
/// Unlike [`crate::validation::Valid`], this extractor does not reject a
/// validation error — errors live in the [`Changeset`] and the handler decides
/// how to respond. It rejects only a body it cannot decode into `T`: 415 for
/// the wrong `Content-Type`, 400 for a value that does not parse, 422 for a
/// single-value field sent more than once (see [`from_urlencoded`]), and on
/// multipart the `security.upload` rejections (400, 413).
///
/// # Unstorable bytes
///
/// Submitted text values are swept for NUL (`U+0000`) before deserialization
/// (issue #2423). A Postgres `TEXT`/`VARCHAR` column cannot hold `0x00`, and no
/// `#[validate(...)]` rule can express that — the value is a perfectly good
/// Rust `String` — so such a field used to fail only at the database, as an
/// unhandled 500. A field that carried one now gets
/// [`NUL_CHARACTER_FIELD_ERROR`] like any other field error, and the value kept
/// for re-render is the author's text with the byte removed. The CSRF token is
/// exempt (no template renders it); file parts of a multipart body are
/// untouched.
///
/// # File parts
///
/// A multipart body keeps its file parts: see [`ChangesetForm::file`].
///
/// # CSRF — no extra developer action in POST handlers
///
/// The extractor reads the `CsrfToken` from request extensions (placed there
/// by [`crate::security::CsrfLayer`]).  Calling
/// [`ChangesetForm::form_tag`] then emits the hidden `_csrf` input
/// automatically — no separate `CsrfToken` parameter needed.
///
/// For GET handlers (new/edit), use [`ChangesetForm::blank`] and pass
/// `csrf.token()` from a `CsrfToken` extractor.
///
/// # Example
///
/// ```rust,ignore
/// #[post("/users")]
/// async fn create(form: ChangesetForm<NewUser>) -> impl IntoResponse {
///     match form.into_valid() {
///         Ok(user) => { /* persist & redirect */ }
///         Err(form) => (StatusCode::UNPROCESSABLE_ENTITY,
///                       form.form_tag("/users", "post", html! {
///                           (form.text_input("name", "Name"))
///                           (form.submit_button("Save"))
///                       })).into_response()
///     }
/// }
/// ```
///
/// [`from_urlencoded`]: super::decode::from_urlencoded
/// [`NUL_CHARACTER_FIELD_ERROR`]: super::nul_bytes::NUL_CHARACTER_FIELD_ERROR
pub struct ChangesetForm<T> {
    /// The validated (or invalid) changeset.
    pub changeset: Changeset<T>,
    pub(crate) csrf_token: Option<String>,
    pub(crate) csrf_field: String,
    /// File parts of a multipart body, in body order. `None` when there are
    /// none. A thin pointer, so `Result<T, Self>` in [`Self::into_valid`]
    /// stays under clippy's `result_large_err` threshold.
    #[allow(
        clippy::box_collection,
        reason = "a `Box<Vec>` is one pointer wide; a `Vec` or `Box<[T]>` pushes `into_valid`'s `Err` over `result_large_err`"
    )]
    pub(crate) files: Option<Box<Vec<FormFile>>>,
}

impl<T> ChangesetForm<T> {
    /// Build a blank form context for GET handlers (new / edit).
    ///
    /// Wraps `data` in a valid [`Changeset`] and stores `csrf_token` so that
    /// [`ChangesetForm::form_tag`] can emit the hidden input automatically.
    ///
    /// ```rust,ignore
    /// #[get("/users/new")]
    /// async fn new_user(csrf: CsrfToken) -> Markup {
    ///     let ctx = ChangesetForm::blank(UserForm::default(), csrf.token());
    ///     ctx.form_tag("/users", "post", html! { (ctx.text_input("name", "Name")) })
    /// }
    /// ```
    pub fn blank(data: T, csrf_token: &str) -> Self {
        Self {
            changeset: Changeset::new(data),
            csrf_token: Some(csrf_token.to_owned()),
            csrf_field: "_csrf".to_owned(),
            files: None,
        }
    }

    /// Construct a display-only `ChangesetForm` with no CSRF token.
    ///
    /// Use this on GET handlers where CSRF middleware is not active, or when
    /// the form will be re-rendered purely for display (e.g. an initial blank
    /// form on a page that does not enforce CSRF).  [`form_tag`](Self::form_tag)
    /// will omit the hidden CSRF input when no token is stored.
    #[must_use]
    pub fn without_csrf(data: T) -> Self {
        Self {
            changeset: Changeset::new(data),
            csrf_token: None,
            csrf_field: "_csrf".to_owned(),
            files: None,
        }
    }

    /// Wrap a pre-built [`Changeset`] (which may already carry validation errors)
    /// in a `ChangesetForm` without a CSRF token.
    ///
    /// Useful in tests and cases where a `Changeset` was produced externally
    /// (e.g. via [`IntoChangeset`]) before constructing a form for rendering.
    #[must_use]
    pub fn from_changeset(changeset: Changeset<T>) -> Self {
        Self {
            changeset,
            csrf_token: None,
            csrf_field: "_csrf".to_owned(),
            files: None,
        }
    }

    /// Override the CSRF form-field name used by [`ChangesetForm::form_tag`].
    ///
    /// Call this when `security.csrf.form_field` is set to something other than
    /// `"_csrf"` (e.g. `"authenticity_token"`).  The `CsrfFormField` extension
    /// populated by [`from_request`](Self::from_request) sets this automatically
    /// for POST handlers; use this builder on GET handlers that construct a blank
    /// form with [`blank`](Self::blank).
    #[must_use]
    pub fn with_csrf_field(mut self, field: impl Into<String>) -> Self {
        self.csrf_field = field.into();
        self
    }

    /// The CSRF token captured from the request, if the CSRF middleware is active.
    pub fn csrf_token(&self) -> Option<&str> {
        self.csrf_token.as_deref()
    }

    /// The first file part named `field`, from a `multipart/form-data` body.
    ///
    /// Returns `None` for a URL-encoded body, for an absent part, and for an
    /// empty optional file input (no file chosen).
    pub fn file(&self, field: &str) -> Option<&FormFile> {
        self.all_files().iter().find(|file| file.field == field)
    }

    /// Every file part named `field`, in body order. Use this for
    /// `<input type="file" multiple>`.
    pub fn files<'a>(&'a self, field: &'a str) -> impl Iterator<Item = &'a FormFile> {
        self.all_files()
            .iter()
            .filter(move |file| file.field == field)
    }

    /// Move every file part out of the form. Call it before
    /// [`into_valid`](Self::into_valid), which consumes the form.
    pub fn take_files(&mut self) -> Vec<FormFile> {
        self.files.take().map(|files| *files).unwrap_or_default()
    }

    /// Attach file parts, as the extractor does for a multipart body. Use it
    /// to build a form with files in a test.
    #[must_use]
    pub fn with_files(mut self, files: Vec<FormFile>) -> Self {
        self.files = (!files.is_empty()).then(|| Box::new(files));
        self
    }

    fn all_files(&self) -> &[FormFile] {
        self.files.as_deref().map_or(&[], Vec::as_slice)
    }

    /// Consume and return only the inner [`Changeset`].
    pub fn into_changeset(self) -> Changeset<T> {
        self.changeset
    }

    /// Return `Ok(T)` if the changeset is valid, `Err(self)` if not.
    ///
    /// The `Err` branch returns the whole `ChangesetForm` (with its CSRF
    /// token) so the handler can immediately call `form.form_tag()` to
    /// re-render with inline errors.
    ///
    /// # Errors
    ///
    /// Returns `Err(self)` when the inner changeset has field-level validation errors.
    pub fn into_valid(self) -> Result<T, Self> {
        if self.changeset.is_valid() {
            Ok(self.changeset.into_inner())
        } else {
            Err(self)
        }
    }
}

/// Dereferences to [`Changeset<T>`] so all changeset methods are available
/// directly on `ChangesetForm<T>` — `form.is_valid()`, `form.errors_for(…)`,
/// etc.
impl<T> std::ops::Deref for ChangesetForm<T> {
    type Target = Changeset<T>;
    fn deref(&self) -> &Self::Target {
        &self.changeset
    }
}

/// Maud rendering methods — emit form HTML with automatic CSRF injection.
#[cfg(feature = "maud")]
impl<T: Serialize> ChangesetForm<T> {
    /// Render a `<form>` element with the stored CSRF token injected as a
    /// hidden input — the field name honours `security.csrf.form_field` from
    /// config, so no developer action is required even for non-default names.
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn form_tag(&self, action: &str, method: &str, content: maud::Markup) -> maud::Markup {
        form_tag_inner(
            action,
            method,
            &self.csrf_field,
            self.csrf_token.as_deref(),
            None,
            content,
        )
    }

    /// Render a labeled `<input type="text">` for `field` using the stored
    /// changeset (value + errors).
    pub fn text_input(&self, field: &str, label: &str) -> maud::Markup {
        text_input(&self.changeset, field, label)
    }

    /// Render a labeled `<input type="text">` with htmx inline-validation
    /// attributes for `field`.
    ///
    /// Delegates to [`text_input_htmx`]; see that function for full docs.
    pub fn text_input_htmx(&self, field: &str, label: &str, validate_url: &str) -> maud::Markup {
        text_input_htmx(&self.changeset, field, label, validate_url)
    }

    /// Render a labeled `<input type="text">` with htmx inline-validation
    /// attributes for `field`, excluding the configured submit-token field
    /// `token_field` from the validation POST.
    ///
    /// Delegates to [`text_input_htmx_with_token_field`]; use this when the app
    /// customizes `[security.submit_token].field_name` (issue #1843). Source the
    /// name from the [`SubmitFormField`](crate::security::SubmitFormField)
    /// extractor.
    pub fn text_input_htmx_with_token_field(
        &self,
        field: &str,
        label: &str,
        validate_url: &str,
        token_field: &str,
    ) -> maud::Markup {
        text_input_htmx_with_token_field(&self.changeset, field, label, validate_url, token_field)
    }

    /// Render a labeled Markdown editor for a rich-text `field` (issue #1255).
    ///
    /// Delegates to [`rich_text_area`]; see that function for the full contract,
    /// including how to render the stored value back out safely.
    pub fn rich_text_area(&self, field: &str, label: &str) -> maud::Markup {
        rich_text_area(&self.changeset, field, label)
    }

    /// Render a labeled Markdown editor for a rich-text `field`, with
    /// caller-supplied chrome labels.
    ///
    /// Delegates to [`rich_text_area_with_labels`]; see [`rich_text_area`] for
    /// the full contract.
    pub fn rich_text_area_with_labels(
        &self,
        field: &str,
        label: &str,
        labels: &RichTextLabels<'_>,
    ) -> maud::Markup {
        rich_text_area_with_labels(&self.changeset, field, label, labels)
    }

    /// Render a Markdown editor with an htmx-driven live preview pane.
    ///
    /// Delegates to [`rich_text_area_htmx`]; see that function for full docs.
    pub fn rich_text_area_htmx(&self, field: &str, label: &str, preview_url: &str) -> maud::Markup {
        rich_text_area_htmx(&self.changeset, field, label, preview_url)
    }

    /// Render a Markdown editor with an htmx-driven live preview pane, with
    /// caller-supplied chrome labels.
    ///
    /// Delegates to [`rich_text_area_htmx_with_labels`]; see
    /// [`rich_text_area_htmx`] for full docs.
    pub fn rich_text_area_htmx_with_labels(
        &self,
        field: &str,
        label: &str,
        preview_url: &str,
        labels: &RichTextLabels<'_>,
    ) -> maud::Markup {
        rich_text_area_htmx_with_labels(&self.changeset, field, label, preview_url, labels)
    }

    /// Render a Markdown editor with an htmx live preview, excluding the
    /// configured submit-token field `token_field` from the preview POST.
    ///
    /// Delegates to [`rich_text_area_htmx_with_token_field`]; use this when the
    /// app customizes `[security.submit_token].field_name` (issue #1843).
    pub fn rich_text_area_htmx_with_token_field(
        &self,
        field: &str,
        label: &str,
        preview_url: &str,
        token_field: &str,
    ) -> maud::Markup {
        rich_text_area_htmx_with_token_field(
            &self.changeset,
            field,
            label,
            preview_url,
            token_field,
        )
    }

    /// Render a Markdown editor with an htmx live preview, excluding the
    /// configured submit-token field `token_field` from the preview POST,
    /// with caller-supplied chrome labels.
    ///
    /// Delegates to [`rich_text_area_htmx_with_token_field_with_labels`]; use
    /// this when the app both customizes `[security.submit_token].field_name`
    /// (issue #1843) and needs translated chrome labels.
    pub fn rich_text_area_htmx_with_token_field_with_labels(
        &self,
        field: &str,
        label: &str,
        preview_url: &str,
        token_field: &str,
        labels: &RichTextLabels<'_>,
    ) -> maud::Markup {
        rich_text_area_htmx_with_token_field_with_labels(
            &self.changeset,
            field,
            label,
            preview_url,
            token_field,
            labels,
        )
    }

    /// Render a `<button type="submit">` with `label`.
    pub fn submit_button(&self, label: &str) -> maud::Markup {
        submit_button(label)
    }
}

impl<S, T> FromRequest<S> for ChangesetForm<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned + validator::Validate + Send,
{
    type Rejection = axum::response::Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let csrf_token = req
            .extensions()
            .get::<crate::security::CsrfToken>()
            .map(|t| t.token().to_string());
        let csrf_field = req
            .extensions()
            .get::<crate::security::csrf::CsrfFormField>()
            .map_or_else(|| "_csrf".to_owned(), |f| f.0.clone());
        // Read only to exempt the field from the NUL check (#2423): `SubmitTokenLayer` consumes
        // the token upstream, but a scaffolded flat form still posts the hidden field.
        let submit_field = req
            .extensions()
            .get::<crate::security::SubmitFormField>()
            .map_or_else(|| "_submit_token".to_owned(), |f| f.0.clone());

        let (req, nul_message) = nul_field_message(req, state).await;
        let (data, nul_fields, files) = decode_form_body::<T, S>(req, state).await?;

        let mut changeset = data.into_changeset();
        for field in nul_fields {
            // The two tokens and the method override are transport plumbing that no template
            // renders: an error keyed under one would leave the form invalid with nothing on
            // screen. `PLUMBING_FIELDS` also holds the defaults, because `CsrfService` accepts
            // the literal `_csrf` even when another name is configured.
            if field == csrf_field
                || field == submit_field
                || PLUMBING_FIELDS.contains(&field.as_str())
            {
                continue;
            }
            changeset.add_error(field, nul_message.as_str());
        }

        Ok(Self {
            changeset,
            csrf_token,
            csrf_field,
            files: (!files.is_empty()).then(|| Box::new(files)),
        })
    }
}
