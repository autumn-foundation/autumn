### Security

- **log, capsule:** the built-in `[log] filter_parameters` list now covers
  `current_password`, `new_password` and `new_password_confirmation`, the
  fields of the change-password and change-email forms that
  `autumn generate auth` writes. Names match exactly, so none of them was
  `password`, and a 5xx on either route wrote both passwords in the clear
  into the failure capsule (`[failure_capture] enabled = true`). They are
  masked everywhere the filter runs: capsules, shadow samples, the dev error
  page and log scrubbing. `[log] unfilter_parameters` opts one back out.
  Replaying a capsule from those routes now hands the handler `[FILTERED]`
  for the passwords, as replaying one from the sign-in form already does.
