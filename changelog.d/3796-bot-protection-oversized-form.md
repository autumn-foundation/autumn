### Fixed

- **bot protection:** A urlencoded form larger than
  `security.upload.max_request_size_bytes` now gets 413, not 400 "CAPTCHA
  token missing". The layer does not read a body that declares a larger
  size. The handler and the CAPTCHA provider do not run. When the body read
  fails, the layer returns 400 and the handler does not run (issue #3796).
