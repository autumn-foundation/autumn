### Changed

- **autumn-ui:** the widget CSS moved from autumn-web to
  `autumn_ui::widgets_css`. `autumn_web::ui::WIDGETS_CSS` and the other
  names still work. `autumn dev --ui` now serves the full widget styles at
  `/static/css/autumn-widgets.css`, not only the design tokens, so a fixture
  that uses an `autumn-*` widget class renders styled.
