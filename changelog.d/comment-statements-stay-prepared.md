### Changed

- **perf:** [no-plugin] Comment threads (`#[commentable]`) keep their
  statements prepared on each connection instead of preparing and closing
  them on every request: the parent check, the page read, the next-page
  check, the reply depth walk, the insert, and the subtree walk of a delete.
  The delete itself lists the subtree's ids in its text, and the whole-thread
  read (`comment_thread`) needs a plan for the size of its thread, so those
  two still run uncached. On Postgres, four page views, a comment and a reply
  cost 80 syscalls instead of 145, 18% fewer instructions and 21% fewer
  allocations (`comment_thread` bench). SQL text and results are unchanged.
