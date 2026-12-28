### Performance

- **plugin-sandbox:** a request to a sandboxed plugin makes about half as many
  allocations. The host defines the functions a guest may import once, when it
  loads the plugin, and no longer for each request. Answers, denials and fuel
  use do not change.
