### Breaking Changes

- **Breaking:** `#[intercept(...)]` with an argument that is not one path, such
  as `#[intercept(MyLayer::new(..))]` or `#[intercept(A, B)]`, is a compile
  error
  ([migration guide](docs/migrations/next.md#routing-an-intercept-argument-that-is-not-a-path-is-an-error)).

### Security

- **routing:** `#[intercept(MyLayer::new(..))]` no longer compiles to a route
  without its layer. The macro dropped the argument with no error, so a layer
  that refuses requests let every one of them through (#4256).
