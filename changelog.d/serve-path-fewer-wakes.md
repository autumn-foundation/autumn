### Performance

- A request on a keep-alive connection wakes its connection task once. Before,
  each phase change (head read, handler started, response sent) woke the task
  again and registered a timer again, so one request polled the connection four
  times or more. The client address is now attached once per connection, not by
  a middleware on each request. A `#[get]` route has no idempotency replay layer,
  because a GET is never replayed. CPU per request in the benchmark app falls by
  up to 10%, depending on the request and the allocator.
