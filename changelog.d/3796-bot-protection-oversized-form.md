### Fixed

- **bot protection:** A urlencoded form larger than the scan limit
  (`security.upload.max_request_size_bytes`) no longer gets a 400 "CAPTCHA
  token missing". The layer reads only the first part of the body to find the
  token, and the handler gets the full body. A form over the request size
  limit now gets the 413 from the body limit. A body read error refuses the
  request before the handler runs (issue #3796).
