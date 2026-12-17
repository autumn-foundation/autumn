### Breaking Changes

- **Breaking:** `Valid<T>` needs `T` to declare who may submit it, with
  `#[derive(Input)]` and `#[input(submit = …)]`. The levels are `public`,
  `secured`, `secured("role", …)`, `authorize("action", resource = Type)` and
  `unchecked, reason = "…"`. The route macros compare the level with the route
  guard at compile time, so an admin-only input on a `#[public]` route does not
  compile (#4013,
  [migration guide](docs/migrations/next.md#validation-validt-inputs-declare-who-may-submit-them)).

### Added

- **input:** `#[repository(api, policy = …)]` routes list the policy level of
  their `NewX` and `UpdateX` inputs. `autumn routes audit` lists each route
  input beside
  the route guard, and lists `unchecked` inputs with their reason. The
  `scaffold`, `auth`, `admin` and `webhook` generators emit the declaration.
