//! The job id the admin dashboard acts on (ADR 0061).

crate::typed_id::string_id! {
    /// The id of one job attempt, as the job admin lists and acts on it.
    ///
    /// The type does not validate. Each queue backend mints its own form
    /// (a database row id, a Redis record key), and the admin hands it back
    /// unchanged. `retry`, `discard` and `cancel` on
    /// [`JobAdminBackend`](crate::job::JobAdminBackend) take one, so a job
    /// name or a queue name passed by mistake does not compile.
    pub struct JobId;
}

/// The empty id, for a [`JobAdminRecord`](crate::job::JobAdminRecord) built
/// with `..Default::default()` before its id is known.
impl Default for JobId {
    fn default() -> Self {
        Self::new(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_the_bare_string() {
        let id = JobId::new("42");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"42\"");
        let back: JobId = serde_json::from_str("\"42\"").unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn default_is_empty_and_compares_with_text() {
        assert_eq!(JobId::default(), "");
        assert_eq!(JobId::from("job-7"), "job-7");
        assert_eq!("job-7", JobId::from("job-7"));
    }
}
