### Fixed

- **step-up:** `#[step_up(max_age = "...")]` with a value too large for a
  `u64` of seconds (for example `"307445734561825861m"`) is now a compile
  error. Before, the macro panicked in a debug build and wrapped to a small
  number (44 seconds for that example) in a release build.
  `autumn_web::step_up::parse_max_age_str` returns `Err` for the same input
  instead of panicking or wrapping.
