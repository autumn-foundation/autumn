### Performance

- The strict config check walks the config schema with one allocation per
  field instead of one per path segment, and keeps the finished schema
  instead of copying it. Boot of the minimal app runs 10.6% fewer
  instructions and makes 44.7% fewer allocations.
