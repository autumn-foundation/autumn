### Performance

- **media:** a new `autumn-media-plugin` migration,
  `20261210000000_media_room_participants_drop_last_seen_idx`, drops the
  `last_seen_at` index on `media_room_participants`. With the index gone, the
  `last_seen_at` refresh on every roster poll and heartbeat is a HOT update.
  On a 2,000-room `DbRoomStore` poll workload, statement buffers drop 38%,
  WAL bytes 59%, and dead tuples 69,120 → 431. The reaper's once-a-minute
  idle sweep reads the table instead (127 buffers at 2,000 rooms). Apps with
  `[media] room_store_backend = "db"` apply it like the first media
  migration.
