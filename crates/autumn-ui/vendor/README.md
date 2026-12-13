# Browser scripts

`src/scripts.rs` embeds each file here. autumn-web and the preview serve
them at the same paths. Each file has LF line ends on every OS
(`.gitattributes`).

## htmx

- **File:** `htmx.min.js`
- **Version:** 2.0.4
- **Source:** <https://unpkg.com/htmx.org@2.0.4/dist/htmx.min.js>
- **License:** BSD 2-Clause (<https://github.com/bigskysoftware/htmx/blob/master/LICENSE>)

### How to update

1. Choose the new version at <https://unpkg.com/htmx.org/>.
2. Download the minified build:

   ```sh
   curl -sL https://unpkg.com/htmx.org@<VERSION>/dist/htmx.min.js \
        -o crates/autumn-ui/vendor/htmx.min.js
   ```

3. Set `HTMX_VERSION` in `crates/autumn-ui/src/scripts.rs` to match.
   `htmx_file_is_the_named_version` fails until the two agree.
4. Run `cargo test -p autumn-ui` and `cargo test -p autumn-web`.
5. Commit the file and the version together.

## htmx SSE extension

- **File:** `sse.js`
- **Source:** the htmx `sse` extension (<https://htmx.org/extensions/sse/>)
- **License:** BSD 2-Clause

## idiomorph

- **File:** `idiomorph.min.js`
- **Source:** <https://unpkg.com/idiomorph@0.3.0/dist/idiomorph-ext.min.js>,
  with the local patch named in the file's header comment
- **License:** BSD 2-Clause (<https://github.com/bigskysoftware/idiomorph/blob/main/LICENSE>)

## Live-reload client

- **File:** `live-reload.js`. Autumn's own code.
- **Served at:** `/__autumn/live-reload.js` by `autumn dev` and by the preview.
- It polls `/__autumn/live-reload`. Keep it free of `innerHTML`, `cssText`
  and `style` attributes: `live_reload_client_polls_the_state_path_safely`
  checks this.

## Theme script

- **File:** `autumn-theme.js`. Autumn's own code.
- **Served at:** `/static/js/autumn-theme.js` and its content-hashed path.
- A blocking `<head>` script. It reads the `autumn.theme` cookie as
  `Theme::from_cookie_headers` does and sets `data-theme` on `<html>`.

## CSRF fill script

- **File:** `autumn-csrf.js`. Autumn's own code.
- **Served at:** `/static/js/autumn-csrf.js` and its content-hashed path.
- It reads the token from `GET /_autumn/csrf` and fills each
  `[data-autumn-csrf]` slot. It writes no markup.
