### Security

- **auth (generated):** `autumn generate auth` now signs the user out on every
  device when it schedules an account deletion (issue #3915).
  `POST /account/delete` and `POST /admin/<table>/<id>/delete` delete all
  tracked sessions and remember-me chains in the same transaction. The
  self-service route also clears the remember-me cookie.
  `POST /account/delete/cancel` now needs step-up, the same as the delete. A
  recent password, TOTP or passkey login gives it. Otherwise the user goes to
  `/reauth`. Apps generated before this change keep the
  old code. Copy the change into `src/routes/auth.rs` to get it.
