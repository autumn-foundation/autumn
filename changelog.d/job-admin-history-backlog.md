### Performance

- **jobs:** the job dashboard's in-memory history no longer rescans every
  queued and delayed job on each enqueue once more than 1,000 are pending.
  A backlog of 4,000 delayed jobs took 1.48 billion instructions to enqueue
  and now takes 64 million; the cost per job no longer grows with the backlog.
  When the history is over its limit, the job that finished first is evicted
  first.
