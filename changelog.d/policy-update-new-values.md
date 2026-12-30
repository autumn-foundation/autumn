### Added

- **authorization:** `Policy::can_update_payload` checks the new values of an
  update, as `can_create_payload` does for a new record. The generated `PUT`
  endpoint calls it after `can_update`. Without it, a policy cannot stop an
  owner from putting their record under another user's name. It adds no rule by
  default, so add it to your policy if you need one. `authorize_update_payload`
  is the call for a hand-written handler.

### Security

- **repository:** the generated `POST` and `PUT` endpoints with a `policy`
  refuse a body that is not a JSON object with a 422. They also took an array of
  the field values, where `can_create_payload` finds no field by name.
