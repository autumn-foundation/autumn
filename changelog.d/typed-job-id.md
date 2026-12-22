### Breaking Changes

- **Breaking:** the job admin takes a typed `autumn_web::job::JobId`
  (ADR 0061, stage 4a). `JobAdminBackend::{retry, discard, cancel}` take
  `&JobId`, and `JobAdminRecord::id` is one. Ids and the JSON shape are
  unchanged ([migration guide](docs/migrations/next.md#jobs-the-job-admin-takes-a-jobid)).
