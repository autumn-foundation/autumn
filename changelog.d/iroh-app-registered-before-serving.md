### Fixed

- An iroh peer that connected in the first moments of a boot could be refused
  although `[iroh] serve_app` is on: the endpoint accepted connections before
  the app's protocol was registered. The protocol is now registered first.
