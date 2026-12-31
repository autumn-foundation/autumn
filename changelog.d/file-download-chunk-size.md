### Performance

- Downloads from the local blob store (`Download::from_blob`,
  `LocalBlobStore::get_stream` and `get_range`) and from
  `Download::from_async_read` now move in chunks of 64 KB instead of 4 KB. A
  download makes far fewer system calls and trips to the blocking thread pool,
  and holds up to about 128 KB of the file in memory.
