### Fixed

- `autumn generate admin` no longer writes a second `SubmitAuthority` impl
  for `Update<Model>` when the app already declares one. An app that declared
  only `UpdatePost` got a conflicting impl (E0119) and did not build.
