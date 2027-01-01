### Performance

- **repositories:** deleting a parent with `dependent(..., on_delete = destroy)`
  now writes its soft-delete children in batches of 1,000. Before, each child
  cost one read and one write. Deleting a post with 1,000 comments sends 7
  statements and not 2,006. A child with hooks, versioning, a ledger, broadcasts,
  a `position(...)` or dependents of its own is still written one row at a time.
