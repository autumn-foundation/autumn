### Changed

- **autumn-ui:** the chart widgets (`sparkline`, `bar_chart`, `line_chart`)
  and the data widgets (`property_list`, `data_table`, `badge`, `avatar`,
  `avatar_group`, `kbd`) moved to `autumn_ui::widgets`, with `SortDir` and
  `a11y::is_blank`. A UI crate can call them with no autumn-web dependency.
  `autumn_web::widgets`, `autumn_web::pagination::SortDir` and
  `autumn_web::a11y::is_blank` still work.
