### Performance

- Boot no longer computes the `sha384` Subresource Integrity hash of every
  framework and plugin asset. `PluginAsset::integrity` computes it the first
  time a tag asks for it. Boot of the minimal app runs 17.9% fewer
  instructions.
