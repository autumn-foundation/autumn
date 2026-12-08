### Changed

- **autumn-ui:** the layout and feedback widgets (`card`, `modal`,
  `drawer`, `tabs`, `button`, `alert`, `toast`, `progress`, `meter`,
  `confirm_action`, ...), `a11y::ButtonType` and the link helpers
  (`link_to`, `button_to`, `method_input`) moved to autumn-ui. A UI crate
  can call them with no autumn-web dependency. `autumn_web::widgets`,
  `autumn_web::links`, `autumn_web::form::method_input` and
  `autumn_web::a11y::ButtonType` still work.
- `button_to`, `button_to_with` and `confirm_action` take the method as
  `impl AsRef<str>`: pass an `http::Method` as before, or a string such as
  `"DELETE"`.
