### Changed

- `CacheResponseLayer` answers a cached page faster. A page in Redis is stored
  as text, not as a JSON array of numbers, so it takes about a third of the
  memory there and a hit uses about 90% fewer CPU instructions. An in-process
  hit shares the page and does not copy it. Pages already in Redis stay valid.
  During a rolling deploy, a replica on the older release renders a page that a
  new replica stored, as for a page that is not in the cache.
