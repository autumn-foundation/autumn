### Performance

- **repository:** on Postgres, the generated `search_page` (and
  `search_page_scoped`) reads the ranked page and its total in one statement
  (`COUNT(*) OVER ()`) instead of a `COUNT(*)` and then the page. A search
  issues one statement fewer and reads about half the heap blocks; the
  `COUNT` still runs for a page past the end. Results are unchanged.
