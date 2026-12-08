### Fixed

- **htmx:** `HtmxFragments::oob` (and `OobSwap::True`, `OuterHTML`,
  `Target(OuterHTML, _)`, `Custom("outerHTML…")`) now puts `hx-swap-oob` on
  the fragment's root element, inside a plain `<template>`. Before, the
  attribute was on a `<template>` carrier, so htmx 2 found no target and did
  not swap the fragment. `Broadcast::publish_html` uses the same root form.
