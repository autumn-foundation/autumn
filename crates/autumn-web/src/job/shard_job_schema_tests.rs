/// Every control migration that touches `autumn_jobs` must be in
/// `SHARD_JOB_SCHEMA`, or shard-local job tables drift (#3072).
#[test]
fn shard_job_schema_lists_every_autumn_jobs_migration() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut touching: Vec<String> = std::fs::read_dir(&dir)
        .expect("migrations dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            // A statement (not a `--` comment) that names the table.
            std::fs::read_to_string(entry.path().join("up.sql")).is_ok_and(|sql| {
                sql.lines()
                    .filter(|line| !line.trim_start().starts_with("--"))
                    .any(|line| {
                        line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                            .any(|word| word == "autumn_jobs")
                    })
            })
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    touching.sort();
    let listed: Vec<String> = super::SHARD_JOB_SCHEMA
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        listed, touching,
        "add the new autumn_jobs migration to SHARD_JOB_SCHEMA"
    );
}
