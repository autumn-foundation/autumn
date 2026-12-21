# 2026-12-19: An upload Autumn stored as `image/png` or `text/plain` was rendered as HTML

## Surface

The `Content-Type` of an uploaded file, from the multipart part header to the
response that serves it:

- `MultipartField::save_to_blob_store` (`crates/autumn-web/src/extract.rs`),
  which records the type a `Blob` carries.
- The local backend's signed-URL route, `storage::local::serve_router`
  (`crates/autumn-web/src/storage/local.rs`), which serves a blob from the
  app's own origin with its stored type.
- `Download::from_blob` (`crates/autumn-web/src/download.rs`), which uses the
  stored type when the handler names none.

Features `multipart` and `storage`. Affects every release that has these
paths; checked on 0.12.0 (trunk-dev bbaf621). Older releases not checked.

## Threat model

Against an app that accepts files the way `docs/guide/storage.md` shows (a
`Multipart` handler calling `save_to_blob_store` on the local backend, the
backend `autumn generate scaffold post cover:Attachment` asks for), a user who
may upload a file, such as a signed-up member attaching a cover to their own
post, can store a file that the app's checks read as `image/png` or
`text/plain` and that a browser renders as `text/html` on the app's origin.
The page can load the app's own scripts (the default CSP allows
`script-src 'self'`, which covers the app's htmx and its CSRF helper, and any
other blob URL), so it acts as the victim with their session.

The app author did what the docs say:

- Without a MIME policy, the scaffold links a stored file only when its type
  is in `LINKABLE_CONTENT_TYPES`, and documents that this check is what keeps
  a stored `.html` from running as same-origin script. `image/png` and
  `text/plain` are on that list.
- With a policy, `storage.md` says to set `security.upload.allowed_mime_types`
  "whenever uploads come from untrusted users". A listed text type
  (`text/plain`, `text/csv`) is admitted on the declared header, and markup is
  refused only when the body starts with `<`.

## Problem

`save_to_blob_store` stored the client's part header verbatim when nothing was
sniffed, and the serving paths replayed the stored value. Two readers then
disagree on what it means:

- Autumn takes the essence as the text before the first `;` (the allow-list,
  the scaffold's check). The `mime` crate, which multer uses to parse the part
  header, accepts `image/png; x="\"; y="a,text/html;z="`: it does not treat
  `\` as an escape inside a quoted string, so it sees two parameters.
- A browser splits a `Content-Type` value on commas outside quoted strings,
  treats `\` as an escape inside them, and uses the last value that parses
  (Fetch, "extract a MIME type"). It sees `image/png; x="\"; y="a` and
  `text/html;z="`, and uses `text/html`.

`chromium.txt`: Chromium renders both split headers as `text/html` even with
`X-Content-Type-Options: nosniff`, and renders the plain and the honestly
quoted values as declared.

## Reproduction

`crates/autumn-web/tests/integration/security/upload_content_type_replay.rs`:

```
cargo test -p autumn-web --test integration_tests -- security::upload_content_type_replay
```

The app is `TestApp` with one upload route that calls `save_to_blob_store` and
returns the blob's signed URL, plus the local backend's serving route. The
test uploads a part with the split header and a body that does not start with
`<`, follows the URL, and reads the served `Content-Type` the way a browser
does (`browser_essence`, checked against the Chromium run).

`trunk-failure.txt` (trunk-dev bbaf621): four tests fail, each with the served
type reading `text/html` to a browser: the policy-free upload, the upload
admitted by `allowed_mime_types = ["text/plain"]`, a blob already stored with
the split type, and `Download::from_blob` of that blob. The tests ran from a
binary holding only these modules, because the consolidated binary needs more
memory than the machine had.

## Fix

`storage::served_content_type` returns a type every reader parses the same
way. A value with a comma, or with a byte outside printable ASCII, is cut to
its lowercased essence. An essence that is not `type/subtype` made of token
characters becomes `application/octet-stream`. Anything else is kept whole,
parameters included. Without a comma a browser reads one value, so its essence
is the text before the first `;`, as Autumn's is.

It is applied where a client's or a stored type crosses into a response:

- `save_to_blob_store` stores the cut form of the client header (the sniffed
  type, when there is one, is unchanged).
- The local serving route and `Download::from_blob` cut the stored type, so
  blobs written before the fix, or written by an app with `BlobStore::put`,
  are covered too.

A type the handler sets itself (`Download::content_type`, the `ct` an app signs
into a direct upload) is passed through, as before.

`after.txt`: the six tests pass, as do the `download`, `storage_local_integration`,
`extractors` and `range` integration modules (70 tests) and the `storage`,
`download` and `extract` unit tests.

## Variants checked

- Direct uploads (`presign_put`): the type is the app's, signed into the URL;
  the guide's example checks it with an exact match. Served through the same
  route, so cut anyway.
- `FormFile::content_type` (`form/multipart.rs`) hands the raw header to the
  app. What the app stores with it is served through the cut on the local
  backend.
- S3 (`autumn-storage-s3`): serves from the bucket's origin, not the app's.
  `save_to_blob_store` now writes the cut type there too.
- The CMS starter's media upload checks the type by exact match. Not affected.
- Image variants re-encode, and record the encoder's type.
- GDPR portability viewer escapes the type it prints; mail attachments parse
  it with lettre and strip control bytes.

## Compatibility

No public signature changes. A stored or served type that had a comma or a
non-printable byte loses its parameters; no registered media type needs either.
Changelog fragment: `changelog.d/upload-content-type-replay.md`.
