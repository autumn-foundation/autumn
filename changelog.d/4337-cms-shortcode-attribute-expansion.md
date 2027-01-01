### Security

- **cms starter:** shortcodes now expand only in text content, never inside a
  tag or attribute value (#4337). A shortcode an author placed in a markdown
  link title or an image `alt`/`title` used to expand inside that attribute,
  where a handler's own quotes broke out of it — so an app handler that
  interpolated request data into an attribute value, as the `add_shortcode`
  docs describe, could be turned into stored XSS. The stock scaffold's
  handlers (`note`, `year`) were not themselves exploitable. Applies to the
  `examples/cms` app and the `autumn new --starter cms` scaffold.
