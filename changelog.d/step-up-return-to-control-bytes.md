### Security

- **step_up:** `validate_return_to` (and so `referer_path` and the generated
  `POST /reauth`) refuses a `return_to` with an ASCII control byte or a
  backslash anywhere. A browser removes tab and newline from a `Location`
  before it parses it, so `/%09/evil.example` passed the `//` check and sent
  the user to `evil.example` right after the re-authentication prompt. The
  `consent`, `commentable` and admin impersonation redirects already refused
  these bytes.
