-- autumn_jobs as the shipped migrations leave it (crates/autumn-web/migrations/*jobs*).
DROP TABLE IF EXISTS autumn_jobs;
\ir ../../../crates/autumn-web/migrations/20260513000000_create_job_queue/up.sql
\ir ../../../crates/autumn-web/migrations/20260519000000_add_trace_context_to_jobs/up.sql
\ir ../../../crates/autumn-web/migrations/20260610000000_add_job_uniqueness_concurrency/up.sql
\ir ../../../crates/autumn-web/migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql
\ir ../../../crates/autumn-web/migrations/20260628000000_add_queue_to_jobs/up.sql
\ir ../../../crates/autumn-web/migrations/20261026170000_add_jobs_queue_name_ready_index/up.sql
\ir ../../../crates/autumn-web/migrations/20261112170000_add_jobs_unique_key_enqueued_index/up.sql
