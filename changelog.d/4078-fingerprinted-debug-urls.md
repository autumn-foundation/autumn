### Documentation

- **assets:** the 0.12.0 note on `autumn_web::assets::Fingerprinted` said that
  it gives content-hashed URLs, with no limit (issue #4078). In a debug build
  without embedded assets, only framework scripts and plugin bundles get a
  content-hashed URL. App files keep their bare `/static` path, so an edit
  shows at once. The API docs and the stories and edge guides now say so.
  Behavior is unchanged.
