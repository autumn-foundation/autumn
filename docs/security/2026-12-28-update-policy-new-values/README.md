# 2026-12-28: A policy could not check the new values of an update

## Surface

`Policy` (`crates/autumn-web/src/authorization.rs`) and the `POST` and `PUT`
endpoints that `#[repository(api = "...", policy = P)]` generates
(`crates/autumn-macros-repository/src/api.rs`).

## Threat model

1. **No rule on new values.** `can_update` gets the stored record only. Against
   an app with an ownership policy, a member can write a record of their own and
   then set its owner column to another user. The victim's list shows it as
   theirs. The member reads nothing, and cannot change the victim's own records.
2. **A body without field names.** serde decodes a struct from an array too.
   `can_create_payload` looks a field up by name, finds none in an array, and a
   rule of the form "refuse if this field has this value" has nothing to refuse.
   A rule that needs a value to be there still refuses.

A `tenant_scoped` repository sets the tenant column itself, so neither crosses
a tenant.

## Reproduction

`crates/autumn-web/tests/integration/security/update_policy_payload.rs`, over
HTTP and a real Postgres:

```
cargo test -p autumn-web --test integration_tests update_policy_payload -- --ignored
```

Output: [trunk-failure.txt](trunk-failure.txt), then [after.txt](after.txt).

## Root cause

The policy trait had a payload check for create and none for update. The payload
checks took any JSON value, but a policy can only read an object.

## Fix

`Policy::can_update_payload(ctx, resource, payload)`, with a default that adds no
rule. The generated `PUT` runs the `"update"` action first and this second, so a
payload rule cannot widen access. The update is decoded from the same value that
the policy checked. Both generated writes refuse a body that is not an object.

Not chosen: to run `can_update` again on the record as it would be after the
change. That covers every app at once, but it refuses a hand-over that an app
allows today.

## Variant sweep

| Path | Result |
| --- | --- |
| Generated `PUT` | calls the new check |
| Generated `POST` | had a check, took an array: now a 422 |
| Generated `DELETE` | no new values |
| Generated endpoints without a `policy` | no rule to skip, not changed |
| `#[authorize("update")]` | stored record only, documented. `authorize_update_payload` is the call for new values |
| A repeated JSON key | the policy and the write both take the last value, tested |
| A `#[serde(alias)]` name | the policy sees the name that the client sent, documented |

## Compatibility

No existing policy changes its answer. An app must add the method to be covered.
An array body to a generated, policy-backed write was accepted and is now a 422.
The API description only ever showed an object.
