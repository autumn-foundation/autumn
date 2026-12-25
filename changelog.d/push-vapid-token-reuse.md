### Performance

- **push:** `WebPush` signs one VAPID token per push service and uses it for up
  to an hour, instead of a new signature for every message. A send to a user
  with two devices runs 22% fewer instructions. `VapidKey::authorization_header`
  still signs on every call.
