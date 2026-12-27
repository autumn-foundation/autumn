### Performance

- **edge:** a capsule does about 45% less work for each request. It builds one
  router instead of two at its start, reads the baked asset map only when a
  page asks for a URL, and the reference host (`autumn edge serve`) stops the
  instance when it has the answer. Rebuild the capsule with `autumn build` to
  get the first two. Responses and fallthroughs do not change.
