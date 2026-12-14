### Fixed

- The forms guide now shows the `validator` dependency line. `#[derive(Validate)]`
  expands to `::validator`, which `autumn new` does not add, so the guide's
  first form failed to compile in a fresh app. It also shows
  `#[validate(crate = "autumn_web::reexports::validator")]` for apps that
  would rather not add the dependency.
