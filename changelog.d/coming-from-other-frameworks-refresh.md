### Documentation

- `docs/guide/coming-from-other-frameworks.md` is current again and adds a
  "Coming From Go" section that maps `net/http`, chi/gin, sqlc/GORM,
  golang-migrate, templ, `context.Context` and friends to Autumn. Corrected:
  `find_by_id` returns `Option` (the old "404 if not found" examples did not
  compile), profile overrides are `[profile.<name>]` sections selected by
  `AUTUMN_ENV`, `/actuator/env` and `/actuator/prometheus` exist, migrations
  can be generated (`autumn generate migration`, `autumn schema diff`), and
  `#[repository(api = …)]` / `autumn generate scaffold` stand in for Rails
  `resources`. The "not shipped yet" list is gone; charts, remember-me,
  password policy and `assert_max_queries` are in the feature map.
