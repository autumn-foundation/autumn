### Fixed

- **edge:** the JavaScript edge host (`autumn edge bundle`) gives the
  autumn-ui error page for its own errors (502 when the origin does not
  answer, 400, 501) when the request's `Accept` names `text/html`, as the Rust
  edge node does. Before, each client got plain text. Other clients still do
  (issue #4073). Run `autumn edge bundle` again to update a deployed bundle.
