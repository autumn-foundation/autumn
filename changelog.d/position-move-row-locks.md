### Changed

- **`position(...)` moves lock only the rows they change.** `move_to`,
  `move_before`, `move_after`, `move_up` and `move_down` locked every row of
  the list, so a one-step move in a list of 20,000 rows wrote 20,011 WAL
  records. It now writes 13. On a kanban workload (65% moves) total buffers
  fall 15 to 18% and WAL falls 15 to 53%. Rows outside the move stay free for
  other writers. The resulting order is the same.
