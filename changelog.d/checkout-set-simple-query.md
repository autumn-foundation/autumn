### Performance

- Every Postgres connection checkout (`Db`, `#[repository]` methods and the
  directory shard router) now sends its `SET statement_timeout` over the
  simple query protocol: one round trip to the database instead of two. On
  the `repository_crud` workload this cuts instructions by 17.9%, allocations
  by 17% and syscalls by 24% per save/find/page round.
