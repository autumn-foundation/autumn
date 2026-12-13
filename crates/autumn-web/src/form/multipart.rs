//! Multipart decoding and `FormFile`.

#[cfg(feature = "multipart")]
use axum::extract::Request;
#[cfg(feature = "multipart")]
use axum::response::IntoResponse;

#[cfg(feature = "multipart")]
use super::decode::decode_pairs_dropping_blank_optional_fields;
#[cfg(feature = "multipart")]
use super::nul_bytes::strip_nul_from_pairs;

/// Decode a `multipart/form-data` body: text parts into `T`, file parts into
/// [`FormFile`]s.
///
/// The parts come through [`crate::extract::Multipart`], so the
/// `security.upload` policy applies: the MIME allowlist, the per-file cap and
/// the request cap. Text parts decode with the same rules as a URL-encoded
/// body. An empty optional file input (no file name, no bytes) is skipped.
#[cfg(feature = "multipart")]
// The `Err` variant is the rejection response itself; see `decode_form_body`.
#[allow(clippy::result_large_err)]
pub(super) async fn decode_multipart<T, S>(
    req: Request,
    state: &S,
) -> Result<(T, Vec<String>, Vec<FormFile>), axum::response::Response>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    let mut multipart = crate::extract::Multipart::from_request_with_route_limit(req, state)
        .await
        .map_err(IntoResponse::into_response)?;

    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut files: Vec<FormFile> = Vec::new();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(IntoResponse::into_response)?
    {
        let Some(name) = field.name().map(str::to_owned) else {
            continue;
        };
        // An empty optional file input (no file chosen) is not a file. On the
        // MIME-policy path `file_name()` reports it as `None`, so test it first:
        // it must not become a blank text value of `T`.
        if field.is_empty_optional_input() {
            continue;
        }
        let file_name = field.file_name().map(str::to_owned);
        let content_type = field.content_type().map(str::to_owned);
        let sniffed_content_type = field.sniffed_content_type().map(str::to_owned);
        let mut bytes = field
            .bytes_limited()
            .await
            .map_err(IntoResponse::into_response)?;
        if let Some(file_name) = file_name {
            if file_name.is_empty() && bytes.is_empty() {
                continue;
            }
            // The sniff buffer can hold more capacity than a small file needs.
            // Many small parts would then keep far more memory than the body.
            bytes.shrink_to_fit();
            files.push(FormFile {
                field: name,
                file_name,
                content_type,
                sniffed_content_type,
                bytes,
            });
        } else {
            let value = String::from_utf8(bytes).map_err(|_| {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    "a multipart text field is not valid UTF-8",
                )
                    .into_response()
            })?;
            pairs.push((name, value));
        }
    }

    // The NUL sweep of the URL-encoded path (#2423), on text fields only: file bytes are not text.
    let nul_fields = strip_nul_from_pairs(&mut pairs);
    let data = decode_pairs_dropping_blank_optional_fields::<T>(pairs)
        .map_err(|e| (e.status(), e.to_string()).into_response())?;
    Ok((data, nul_fields, files))
}

/// One file part of a `multipart/form-data` body (issue #3394).
///
/// [`ChangesetForm::file`], [`ChangesetForm::files`] and
/// [`ChangesetForm::take_files`] return these. The bytes are in memory. The
/// `security.upload` per-file cap and request cap limit their size.
///
/// [`ChangesetForm::file`]: super::changeset_form::ChangesetForm::file
/// [`ChangesetForm::files`]: super::changeset_form::ChangesetForm::files
/// [`ChangesetForm::take_files`]: super::changeset_form::ChangesetForm::take_files
#[derive(Clone)]
pub struct FormFile {
    pub(super) field: String,
    file_name: String,
    content_type: Option<String>,
    sniffed_content_type: Option<String>,
    bytes: Vec<u8>,
}

impl FormFile {
    /// Make a file part, as the extractor does for a multipart body. Use it
    /// with [`ChangesetForm::with_files`] to build a form in a test.
    ///
    /// [`ChangesetForm::with_files`]: super::changeset_form::ChangesetForm::with_files
    #[must_use]
    pub fn new(
        field: impl Into<String>,
        file_name: impl Into<String>,
        content_type: Option<String>,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            field: field.into(),
            file_name: file_name.into(),
            content_type,
            sniffed_content_type: None,
            bytes,
        }
    }

    /// The form field name (`name="avatar"`).
    #[must_use]
    pub fn field(&self) -> &str {
        &self.field
    }

    /// The file name the client sent. The client can send any text: `../`, a
    /// NUL, control characters. Do not use it as a storage path, and escape it
    /// when you show it.
    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// The `Content-Type` the client sent. The client can set any value.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    /// The content type found from the bytes. Set only when a
    /// `security.upload` MIME policy is on and the format is known.
    #[must_use]
    pub fn sniffed_content_type(&self) -> Option<&str> {
        self.sniffed_content_type.as_deref()
    }

    /// The file contents.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The file contents, moved out.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The size in bytes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.bytes.len()
    }

    /// `true` for a zero-byte file.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Shows the size, not the bytes: a file can be large, and its contents do not
/// belong in a log.
impl std::fmt::Debug for FormFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormFile")
            .field("field", &self.field)
            .field("file_name", &self.file_name)
            .field("content_type", &self.content_type)
            .field("sniffed_content_type", &self.sniffed_content_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}
