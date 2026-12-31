### Changed

- **mail:** `css-inline` moves from 0.27 to 1.0. An inlined email now also gets
  the HTML attributes that Outlook reads for `background-color`, `text-align`,
  `vertical-align`, `border-spacing` and `border: none`, not only for `width`
  and `height`. A `<style>` tag with no rules left is removed.
