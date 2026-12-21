### Security

- **storage:** an uploaded file's `Content-Type` is stored and served in a
  form every reader parses to the same type. `MultipartField::save_to_blob_store`
  recorded the client's part header verbatim, and the local backend's signed
  URLs and `Download::from_blob` replayed it from the app's origin. A header
  such as `image/png; x="\"; y="a,text/html;z="` passed
  `security.upload.allowed_mime_types` (with `text/plain` listed) and the
  generated scaffold's linkable-type check, and browsers rendered it as
  `text/html`. A type with a comma or a byte outside printable ASCII is now
  cut to its essence, and an essence that is not `type/subtype` becomes
  `application/octet-stream`. Blobs already stored that way are cut when
  served. Plain types and their parameters (`text/plain; charset=utf-8`) are
  unchanged.
