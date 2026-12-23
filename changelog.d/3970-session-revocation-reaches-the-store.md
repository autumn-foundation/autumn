### Added

- `SessionStore::revoke_digests` and `autumn_web::session::revoke_digests`. An
  app that revokes tracked sessions tells its session store, so a store that
  copies sessions to an edge can remove the copies (#3970).

### Fixed

- `autumn generate auth`: each revoke path (one device, "sign out everywhere
  else", password change and reset, TOTP and passkey changes, account deletion)
  now tells the session store, in the same transaction. A revoked session no
  longer keeps its edge identity until `expires_at`. An app that is already
  generated must add the call: see "Revocation and session stores" in
  `docs/guide/authentication.md` (#3970).
