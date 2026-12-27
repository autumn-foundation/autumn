//! Why an `autumn schema` command stopped.

use std::path::PathBuf;

use crate::exit::Exit;

/// Why an `autumn schema` command stopped. Every kind exits 1, and `main`
/// prints it after `error: `.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    /// A path that must be a directory is not one.
    #[error("{} is not a directory", .0.display())]
    NotADirectory(PathBuf),
    /// `schema width` found declarations over the cap. The text is the report.
    #[error("{0}")]
    WidthFindings(String),
    /// `schema doctor` printed its report, and these checks are errors.
    #[error("schema doctor found {} error check(s): {}", .0.len(), .0.join(", "))]
    DoctorErrors(Vec<String>),
    /// A step failed. The text says which, and why.
    #[error("{0}")]
    Failed(String),
    /// A config source exists but cannot be used.
    #[error("{0}")]
    ConfigFile(#[from] crate::migrate::ConfigError),
}

/// A failed step's message. Most steps describe their failure in a sentence.
impl From<String> for SchemaError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<SchemaError> for Exit {
    fn from(error: SchemaError) -> Self {
        match error {
            SchemaError::ConfigFile(error) => error.into(),
            other => Self::failure(format!("error: {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SchemaError;
    use crate::exit::Exit;

    #[test]
    fn every_error_exits_1_after_the_error_prefix() {
        let exit = Exit::from(SchemaError::NotADirectory("nope".into()));
        assert_eq!(exit.code(), 1);
        assert_eq!(exit.message(), Some("error: nope is not a directory"));
    }

    #[test]
    fn doctor_errors_name_each_check() {
        let error = SchemaError::DoctorErrors(vec!["project-root".into(), "snapshot".into()]);
        assert_eq!(
            error.to_string(),
            "schema doctor found 2 error check(s): project-root, snapshot"
        );
    }

    #[test]
    fn a_failed_step_prints_its_text() {
        assert_eq!(SchemaError::from("boom".to_owned()).to_string(), "boom");
    }
}
