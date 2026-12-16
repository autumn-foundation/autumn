### Security

- **constela:** a document can no longer write a `data-*` attribute that a
  script on an Autumn page acts on: `data-hx-*` (htmx reads it as `hx-*`),
  `data-sse-*`, `data-ws-*`, `data-autumn-*` and `data-webmcp-*`. Rendered
  into an htmx page as the guide shows, `data-hx-post` with
  `data-hx-trigger="load"` sent a request the document chose as the viewer,
  with the CSRF header, on render. Such a document now fails validation with
  `constela.attr_not_allowed`. Other `data-*` attributes are unchanged.
