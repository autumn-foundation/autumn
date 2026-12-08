//! The error type of config loading.

use thiserror::Error;

/// Errors that can occur when loading or validating configuration.
///
/// Returned by [`AutumnConfig::load`](super::AutumnConfig::load),
/// [`AutumnConfig::load_from`](super::AutumnConfig::load_from), and
/// [`DatabaseConfig::validate`](super::DatabaseConfig::validate).
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::{AutumnConfig, ConfigError};
/// use std::path::Path;
///
/// let result = AutumnConfig::load_from(Path::new("nonexistent.toml"));
/// // Returns Ok(defaults) when file is missing -- not an error
/// assert!(result.is_ok());
/// ```
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The config file exists but could not be read.
    #[error("failed to read autumn.toml: {0}")]
    Io(#[from] std::io::Error),

    /// The config file contains invalid TOML syntax.
    #[error("invalid autumn.toml: {0}")]
    Parse(#[from] toml::de::Error),

    /// A configuration value failed semantic validation (e.g., invalid
    /// database URL scheme).
    #[error("configuration error: {0}")]
    Validation(String),

    /// The credentials file exists but could not be decrypted.
    #[error("credentials error: {0}")]
    Credentials(String),

    /// A project-root `.env` file exists but could not be read or parsed.
    #[error("dotenv error: {0}")]
    Dotenv(String),
}
