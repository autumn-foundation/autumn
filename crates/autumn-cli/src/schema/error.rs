//! Why an `autumn schema` command stopped.

use std::path::PathBuf;

use crate::exit::Exit;

/// Why an `autumn schema` command stopped. Every kind exits 1, and `main`
/// prints it after `error: `.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// `--from` was not given, and the app has no models to read.
    #[error(
        "no models found at {} or {} — pass --from to point at your models file or directory",
        dir.display(),
        file.display()
    )]
    NoModels {
        /// The `src/models` directory that was looked for.
        dir: PathBuf,
        /// The `src/models.rs` file that was looked for.
        file: PathBuf,
    },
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
}

impl SchemaError {
    /// Another error, by its text.
    pub fn failed(error: impl std::fmt::Display) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<SchemaError> for Exit {
    fn from(error: SchemaError) -> Self {
        Self::failure(format!("error: {error}"))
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
    fn no_models_names_both_layouts() {
        let error = SchemaError::NoModels {
            dir: "src/models".into(),
            file: "src/models.rs".into(),
        };
        assert_eq!(
            error.to_string(),
            "no models found at src/models or src/models.rs — pass --from to point at your \
             models file or directory"
        );
    }

    #[test]
    fn a_failed_step_prints_its_text() {
        assert_eq!(SchemaError::failed("boom").to_string(), "boom");
    }
}
