### Performance

- `delete_many` on a repository with `commit_hooks = true` queues the
  `after_delete_commit` hooks with one `INSERT` for each 1,000 rows, not one for
  each row. On Postgres, a bulk delete of 1,000 rows sends 6 statements instead
  of 1,005. Hook order, vetoes and idempotent retries are unchanged.
