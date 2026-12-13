//! URL-encoded form decoding and its errors.

use axum::extract::{FromRequest, Request};
use axum::response::IntoResponse;

use super::multipart::FormFile;
#[cfg(feature = "multipart")]
use super::multipart::decode_multipart;
use super::nul_bytes::strip_nul_from_pairs;

/// Decode a form body — URL-encoded always, multipart when that feature is on.
///
/// Returns the decoded `T`, the names of the fields whose submitted value
/// carried a NUL byte (#2423), and the file parts of a multipart body. NUL
/// values are cleaned before `T` is built, so the caller only has to decide
/// what to say about them.
// The `Err` variant is `axum::response::Response` (128 bytes), the ready-made rejection; boxing
// it would add an allocation to every rejection. Allowed here, not workspace-wide, so the lint
// stays on for error types this crate controls.
#[allow(clippy::result_large_err)]
pub(super) async fn decode_form_body<T, S>(
    req: Request,
    state: &S,
) -> Result<(T, Vec<String>, Vec<FormFile>), axum::response::Response>
where
    T: serde::de::DeserializeOwned + validator::Validate + Send,
    S: Send + Sync,
{
    let content_type = req
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();

    #[cfg(feature = "multipart")]
    if crate::media_type::is_media_type(&content_type, "multipart/form-data") {
        return decode_multipart(req, state).await;
    }

    // The same Content-Type gate axum's `Form`/`RawForm` apply. `Bytes` ignores Content-Type, so
    // it must be checked here.
    if !crate::media_type::is_media_type(&content_type, "application/x-www-form-urlencoded") {
        return Err((
            axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Form requests must have `Content-Type: application/x-www-form-urlencoded`",
        )
            .into_response());
    }

    // Buffer through axum's `Bytes` extractor so `DefaultBodyLimit` applies; a bare
    // `to_bytes(.., usize::MAX)` would accept an unbounded body.
    let (parts, body) = req.into_parts();
    let bytes_req = Request::from_parts(parts, body);
    let bytes = axum::body::Bytes::from_request(bytes_req, state)
        .await
        .map_err(IntoResponse::into_response)?;

    let mut pairs = parse_urlencoded_pairs(&bytes);
    let nul_fields = strip_nul_from_pairs(&mut pairs);
    let data = decode_pairs_dropping_blank_optional_fields::<T>(pairs)
        .map_err(|e| (e.status(), e.to_string()).into_response())?;
    Ok((data, nul_fields, Vec::new()))
}

/// Deserialize `T` from `application/x-www-form-urlencoded` bytes, tolerating
/// blank values for non-string `Option<T>` fields (a number/date/uuid input
/// the user left empty submits `field=`, which the part parser otherwise
/// rejects outright — an empty string is not a valid `i32`/`Uuid`/etc., so it
/// never gets the chance to become "missing" and deserialize as `None`).
///
/// [`serde_path_to_error`] pinpoints exactly which field a decode failure
/// came from; if that field's submitted value is blank, drop just that one
/// pair and retry. This converges within (number of blank fields) iterations
/// and never touches a field that decoded successfully — critically, it
/// leaves a blank *required* `String` field's pair alone (an empty string
/// already deserializes fine for `String`, so that field never appears as
/// the error path), letting it flow into the `Changeset` as a real
/// validation error instead of being dropped into a spurious "missing
/// field" decode failure. A genuinely malformed (non-blank) value still
/// fails immediately, matching the "undecodable body is a hard 400" contract.
///
/// # Scope: any field that already tolerates a missing key
///
/// This helper can only observe "decoding this field's blank value failed,
/// and removing the key fixes it" — it cannot see the target type, so it
/// cannot distinguish `Option<T>` from a required `#[serde(default)]` field
/// (e.g. [`checkbox_input`]'s documented `#[serde(default)] published: bool`
/// convention for an unchecked box). Dropping the key makes both resolve to
/// whatever that field already treats a *missing* key as — `None` or the
/// `#[serde(default)]` value respectively. This is intentionally consistent
/// rather than a leak: a field with no such tolerance (no `Option`, no
/// `#[serde(default)]`) still hard-fails, because removing its key surfaces
/// a *missing field* error next iteration instead of resolving — see
/// `blank_required_field_without_default_still_fails_to_decode` for the
/// guarantee. And nothing new is reachable through this leniency: a client
/// that wants a `#[serde(default)]` field to take its default value could
/// already get that by omitting the key entirely.
///
/// # Repeated keys (issue #3394)
///
/// A repeated key fills a sequence field (`Vec<T>`, `HashSet<T>`,
/// `Option<Vec<T>>`). On a single-value field it is a
/// [`FormDecodeError::is_repeated_field`] error. That check runs before the
/// blank drop, so `count=&count=5` never decodes as `5`. A blank element of a
/// typed sequence (`ids=`) is dropped like a blank `Option`.
/// `verification/form_decode.rs` models one step of this loop.
pub fn decode_urlencoded_dropping_blank_optional_fields<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> Result<T, FormDecodeError> {
    decode_pairs_dropping_blank_optional_fields(parse_urlencoded_pairs(bytes))
}

/// Parse an `application/x-www-form-urlencoded` body into owned key/value
/// pairs — the form in which the #2423 NUL sweep can still name the offending
/// field.
pub fn parse_urlencoded_pairs(bytes: &[u8]) -> Vec<(String, String)> {
    url::form_urlencoded::parse(bytes)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// The blank-optional-dropping retry loop itself, over already-parsed pairs.
///
/// See [`decode_urlencoded_dropping_blank_optional_fields`] for the contract;
/// this is the same function with the parse step hoisted out so callers can
/// inspect and clean the pairs first.
pub fn decode_pairs_dropping_blank_optional_fields<T: serde::de::DeserializeOwned>(
    mut pairs: Vec<(String, String)>,
) -> Result<T, FormDecodeError> {
    loop {
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .finish();
        let deserializer = serde_html_form::Deserializer::from_bytes(encoded.as_bytes());
        match serde_path_to_error::deserialize(deserializer) {
            Ok(data) => return Ok(data),
            Err(err) => match next_retry(&pairs, err.path()) {
                Retry::DropPair(pos) => {
                    pairs.remove(pos);
                }
                Retry::DropBlanksOf(field) => {
                    pairs.retain(|(k, v)| !(*k == field && v.is_empty()));
                }
                Retry::Repeated(field) => return Err(FormDecodeError::repeated(field)),
                Retry::Stop => return Err(FormDecodeError::invalid(err)),
            },
        }
    }
}

/// What the retry loop does after a decode error at `path`.
///
/// Each retry removes all the blank pairs of one key, so the loop runs at most
/// once for each field of `T`. It never runs once for each pair: a body of
/// many blank `ids=` would then cost one full decode per pair.
pub(super) enum Retry {
    /// Remove the pair at this index and decode again.
    DropPair(usize),
    /// Remove every blank pair with this key and decode again.
    DropBlanksOf(String),
    /// Stop: a single-value field got more than one value.
    Repeated(String),
    /// Stop with the decode error.
    Stop,
}

/// Find the blank pairs that caused a decode error, if there are any.
///
/// - `field`: a single-value field. More than one pair with that key is a
///   repeat. Else the blank pair with that key.
/// - `field[n]`: element `n` of a sequence field. If the `n`-th pair with that
///   key is blank, every blank pair of that key fails the same way, so all of
///   them go.
/// - Any other path: nothing to drop.
pub(super) fn next_retry(pairs: &[(String, String)], path: &serde_path_to_error::Path) -> Retry {
    let mut segments = path.iter();
    let Some(serde_path_to_error::Segment::Map { key: field }) = segments.next() else {
        return Retry::Stop;
    };
    let mut same_key = pairs.iter().enumerate().filter(|(_, (k, _))| k == field);
    match (segments.next(), segments.next()) {
        (None, _) => {
            if pairs.iter().filter(|(k, _)| k == field).nth(1).is_some() {
                return Retry::Repeated(field.clone());
            }
            same_key
                .find(|(_, (_, v))| v.is_empty())
                .map_or(Retry::Stop, |(i, _)| Retry::DropPair(i))
        }
        (Some(serde_path_to_error::Segment::Seq { index }), None) => {
            if same_key.nth(*index).is_some_and(|(_, (_, v))| v.is_empty()) {
                Retry::DropBlanksOf(field.clone())
            } else {
                Retry::Stop
            }
        }
        _ => Retry::Stop,
    }
}

/// Decode an `application/x-www-form-urlencoded` body into `T` (issue #3394).
///
/// The same decoder [`ChangesetForm`] uses. Use it in a handler that reads
/// the raw body as `Bytes`:
///
/// - A repeated key fills a `Vec<T>`, `HashSet<T>` or `Option<Vec<T>>` field.
/// - A repeated key on a single-value field is an error with status 422.
/// - A blank value for a typed `Option<T>` (`age=`) decodes as `None`. A blank
///   element of a typed sequence (`ids=`) is dropped.
/// - A value that does not parse is an error with status 400.
///
/// Brackets are part of the key: `ids[]=1` does not fill `ids`. Use
/// `#[serde(alias = "ids[]")]` to accept both spellings.
///
/// Only `Vec`-like fields take repeats. A fixed-size array (`[i64; 2]`) and a
/// newtype around a `Vec` take one value, so a repeat on them is a 422.
///
/// # Example
///
/// ```
/// #[derive(serde::Deserialize)]
/// struct Selection {
///     #[serde(default)]
///     ids: Vec<i64>,
/// }
///
/// let selection: Selection = autumn_web::form::from_urlencoded(b"ids=1&ids=2").unwrap();
/// assert_eq!(selection.ids, [1, 2]);
/// ```
///
/// # Errors
///
/// Returns a [`FormDecodeError`] when the body does not decode into `T`.
/// [`FormDecodeError::status`] tells a 400 from a 422.
///
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
pub fn from_urlencoded<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, FormDecodeError> {
    decode_urlencoded_dropping_blank_optional_fields(body)
}

/// The longest field name a [`FormDecodeError`] message repeats.
pub(super) const MAX_REPORTED_FIELD_CHARS: usize = 64;

/// Why a form body did not decode into its target type (issue #3394).
///
/// - A **repeated field**: a single-value field got its key more than once
///   (`name=a&name=b`). [`status`](Self::status) is 422. The decoder does not
///   select one of the values.
/// - An **invalid body**: a value does not parse, or a required field is
///   missing. [`status`](Self::status) is 400.
#[derive(Debug, Clone)]
pub struct FormDecodeError {
    field: Option<String>,
    kind: FormDecodeErrorKind,
}

#[derive(Debug, Clone)]
pub(super) enum FormDecodeErrorKind {
    Repeated,
    Invalid(serde_path_to_error::Error<serde_html_form::de::Error>),
}

impl FormDecodeError {
    const fn repeated(field: String) -> Self {
        Self {
            field: Some(field),
            kind: FormDecodeErrorKind::Repeated,
        }
    }

    fn invalid(err: serde_path_to_error::Error<serde_html_form::de::Error>) -> Self {
        let field = err.path().iter().find_map(|segment| match segment {
            serde_path_to_error::Segment::Map { key } => Some(key.clone()),
            _ => None,
        });
        Self {
            field,
            kind: FormDecodeErrorKind::Invalid(err),
        }
    }

    /// `true` when a single-value field got its key more than once.
    #[must_use]
    pub const fn is_repeated_field(&self) -> bool {
        matches!(self.kind, FormDecodeErrorKind::Repeated)
    }

    /// The top-level form field that failed, when serde names one. A
    /// missing-field error names no path, so it returns `None`.
    #[must_use]
    pub fn field(&self) -> Option<&str> {
        self.field.as_deref()
    }

    /// 422 for a repeated field, 400 for every other failure.
    #[must_use]
    pub const fn status(&self) -> http::StatusCode {
        match self.kind {
            FormDecodeErrorKind::Repeated => http::StatusCode::UNPROCESSABLE_ENTITY,
            FormDecodeErrorKind::Invalid(_) => http::StatusCode::BAD_REQUEST,
        }
    }

    #[cfg_attr(not(feature = "nested-form"), allow(dead_code))]
    /// The `serde_path_to_error` error of an invalid body. `None` for a
    /// repeated field.
    pub(crate) const fn invalid_error(
        &self,
    ) -> Option<&serde_path_to_error::Error<serde_html_form::de::Error>> {
        match &self.kind {
            FormDecodeErrorKind::Invalid(err) => Some(err),
            FormDecodeErrorKind::Repeated => None,
        }
    }
}

impl std::fmt::Display for FormDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            FormDecodeErrorKind::Repeated => {
                // The key comes from the request when `T` is a map, so bound it
                // and remove control and bidi characters before it reaches a
                // response or a log.
                let field = self.field.as_deref().unwrap_or_default();
                let mut shown: String = field
                    .chars()
                    .filter(|c| is_printable_key_char(*c))
                    .take(MAX_REPORTED_FIELD_CHARS)
                    .collect();
                if field
                    .chars()
                    .filter(|c| is_printable_key_char(*c))
                    .nth(MAX_REPORTED_FIELD_CHARS)
                    .is_some()
                {
                    shown.push('…');
                }
                write!(
                    f,
                    "form field `{shown}` takes one value, but the form sent it more than once"
                )
            }
            FormDecodeErrorKind::Invalid(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for FormDecodeError {}

/// `false` for control, bidi and zero-width characters. These can hide or
/// reorder text in a log line.
pub(super) const fn is_printable_key_char(c: char) -> bool {
    !c.is_control()
        && !matches!(
            c,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
        )
}

/// Fuzzing seam: run the `application/x-www-form-urlencoded` body decoder
/// (including the blank-optional-field retry loop) over arbitrary bytes.
/// Deserializes into a permissive `HashMap` so any well-formed pair shape is
/// accepted and only panics (not decode errors) are of interest.
///
/// Compiled only under `--cfg fuzzing`; the published crate is unaffected.
/// See `fuzz/fuzz_targets/body.rs`.
#[cfg(fuzzing)]
pub fn __fuzz_decode_urlencoded(bytes: &[u8]) {
    let _ = decode_urlencoded_dropping_blank_optional_fields::<
        std::collections::HashMap<String, String>,
    >(bytes);
}
