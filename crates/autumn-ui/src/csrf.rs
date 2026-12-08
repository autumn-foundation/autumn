//! The CSRF values a form writes: the token and the name of its field.
//!
//! The server sets both on each request. autumn-web's `CsrfLayer` puts them
//! in the request extensions, and with the `axum` feature each one is a
//! request extractor. A fixture or a test builds them with
//! [`CsrfToken::new`] and [`CsrfFormField`].
//!
//! autumn-web re-exports both at `autumn_web::security`.

/// The default name of the hidden CSRF form field.
pub const DEFAULT_CSRF_FIELD: &str = "_csrf";

/// The name of the CSRF form field the server checks.
///
/// A form writes its hidden CSRF input under this name. With the `axum`
/// feature it is a request extractor: it reads the value the CSRF layer
/// set, and gives [`DEFAULT_CSRF_FIELD`] when there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsrfFormField(pub String);

impl Default for CsrfFormField {
    fn default() -> Self {
        Self(DEFAULT_CSRF_FIELD.to_owned())
    }
}

/// The CSRF token of the request, for a hidden form input or a header.
///
/// With the `axum` feature it is a request extractor. It reads the token
/// the CSRF layer set. With no layer (CSRF off), the token is empty and
/// nothing checks it, so one handler works in every profile. Take
/// `Option<CsrfToken>` to know whether CSRF is on: it is `None` with CSRF
/// off.
///
/// ```rust
/// use autumn_ui::csrf::CsrfToken;
///
/// let token = CsrfToken::new("abc".to_owned());
/// assert_eq!(token.token(), "abc");
/// assert_eq!(token.to_string(), "abc");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsrfToken(String);

impl CsrfToken {
    /// A token with this value. The server makes the real one; use this in
    /// a fixture or a test.
    #[must_use]
    pub const fn new(token: String) -> Self {
        Self(token)
    }

    /// The token value, for a hidden form input or a header.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CsrfToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(feature = "axum")]
impl<S> axum_core::extract::FromRequestParts<S> for CsrfToken
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    /// The token the CSRF layer set. With no layer, an empty token.
    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(|| Self(String::new())))
    }
}

#[cfg(feature = "axum")]
impl<S> axum_core::extract::OptionalFromRequestParts<S> for CsrfToken
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned())
    }
}

#[cfg(feature = "axum")]
impl<S> axum_core::extract::FromRequestParts<S> for CsrfFormField
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    /// The field name the CSRF layer set. With no layer, `_csrf`.
    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned().unwrap_or_default())
    }
}

#[cfg(feature = "axum")]
impl<S> axum_core::extract::OptionalFromRequestParts<S> for CsrfFormField
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::{CsrfFormField, CsrfToken, DEFAULT_CSRF_FIELD};

    #[test]
    fn the_default_field_is_csrf() {
        assert_eq!(CsrfFormField::default().0, DEFAULT_CSRF_FIELD);
        assert_eq!(DEFAULT_CSRF_FIELD, "_csrf");
    }

    #[test]
    fn a_token_shows_its_value() {
        let token = CsrfToken::new("t".to_owned());
        assert_eq!(token.token(), "t");
        assert_eq!(format!("{token}"), "t");
    }
}
