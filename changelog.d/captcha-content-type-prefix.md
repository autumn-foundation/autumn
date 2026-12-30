### Security

- **bot protection:** the CAPTCHA layer now challenges every request that a
  `Form<T>` handler reads as a form. `Form` accepts any `Content-Type` that
  starts with `application/x-www-form-urlencoded`, but since 0.9.0 the layer
  challenged only the exact media type. A client that sent
  `application/x-www-form-urlencoded-x` reached the handler with no CAPTCHA
  token, on the sign-in and sign-up forms of `autumn generate auth` too. The
  submit-token guard reads its token from the same requests now. A browser
  never sends such a type, so no real form changes.
