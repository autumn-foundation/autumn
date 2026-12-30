### Performance

- **counter caches:** a bulk delete of counter-cached rows reads the batch, not
  the whole parent table. `delete_many`, the bulk `dependent` cascades and
  retention sweeps counted the children of every parent row. Now one `UPDATE`
  finds each parent by its primary key. On a forum with 64,000 posts and 2.1
  million comments, deleting 100 comments reads 4,261 buffers and not
  4,742,787. On Postgres the parents are also locked in id order.
