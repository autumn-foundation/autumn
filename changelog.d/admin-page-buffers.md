### Performance

- **admin:** the pages of the admin panel cost less CPU and memory. A page is
  written into one buffer instead of being copied from buffer to buffer, and a
  cell of a list no longer makes its own string. The HTML is the same.
