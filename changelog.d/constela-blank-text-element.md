### Fixed

- **view (experimental):** a blank value in a text-only paragraph, heading or
  same-app link no longer makes a lowered Constela page answer `422` under
  `Lowering::require_portable`. The lowering drops the element, as it drops
  blank text between blocks. Before, the element became web-only `Raw`
  markup (#4164).
