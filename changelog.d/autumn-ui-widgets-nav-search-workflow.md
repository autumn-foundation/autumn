### Changed

- **autumn-ui:** the navigation widgets (`breadcrumb`, `nav_link`,
  `nav_bar`, `locale_switcher`, `theme_toggle`, `popover`,
  `dropdown_menu`, ...), the search widgets (`active_search`,
  `autocomplete_input`) and the workflow widgets (`transition_controls`,
  `bulk_actions_form`) moved to autumn-ui, with `CsrfToken` and
  `CsrfFormField` (`autumn_ui::csrf`). A UI crate can call them with no
  autumn-web dependency. `autumn_web::widgets` and `autumn_web::security`
  still export them.
- `autumn_ui::widgets::autocomplete_input_with_values` pre-fills an
  autocomplete from submitted values. `autocomplete_input_for` still takes
  a `&Changeset`.
- `MenuEntry::action` takes the method as `impl AsRef<str>`: pass an
  `http::Method` as before, or a string such as `"DELETE"`.
