//! Arguments of `assets`, `config` and `credentials`.

use clap::Subcommand;

/// Subcommands for `autumn assets`.
#[derive(Subcommand)]
pub enum AssetsCommands {
    /// Download a JS dependency, compute a sha384 SRI hash, and record it in the manifest.
    ///
    /// Example: `autumn assets add htmx@2.0.4`
    Add {
        /// Package spec in `<name>@<version>` format (e.g. `htmx@2.0.4`).
        spec: String,
        /// Override the download URL (required for packages not in the built-in registry).
        #[arg(long)]
        url: Option<String>,
    },
    /// Print all pinned JS dependencies with their version and integrity hash.
    List,
    /// Re-download and re-pin a dependency (or all if no name given).
    ///
    /// Examples:
    ///   `autumn assets update htmx`         — re-pin the recorded version
    ///   `autumn assets update htmx@2.0.5`   — re-pin to a new version
    ///   `autumn assets update`               — refresh all vendored assets
    Update {
        /// Name or `<name>@<version>` spec to update. Omit to update all.
        name: Option<String>,
    },
    /// Recompute sha384 hashes for all vendored files and compare to the manifest.
    Verify,
}

/// Subcommands for `autumn config`.
#[derive(Subcommand)]
pub enum ConfigCommands {
    /// List all active config overrides.
    ///
    /// Prints key, current value, and last-updated timestamp for every key
    /// that has been set via `autumn config set`.  Keys using their compile-time
    /// default are not shown.
    List,
    /// Print the stored override for a single config key.
    ///
    /// Exits with a non-zero code and a clear message when the key has no
    /// active override (i.e. the application is using the compile-time default).
    Get {
        /// Config key name (must be declared in the application schema).
        key: String,
    },
    /// Set a runtime config key to a new value.
    ///
    /// The value is stored as-is; type validation is performed by the running
    /// application when it reads the key. To check that a value is valid before
    /// setting it, verify the declared type in the application schema.
    ///
    /// Every set records actor, old value, and new value in the change log.
    Set {
        /// Config key name.
        key: String,
        /// New raw value (must be parseable as the key's declared type).
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Actor identifier stored in the change log (e.g. your email).
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Revert a config key to its compile-time default.
    ///
    /// Removes the active override so the running application falls back to
    /// the value declared in its `ConfigRegistry`.
    Unset {
        /// Config key name.
        key: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Show the change history for a config key.
    ///
    /// Prints actor, old value, new value, and timestamp for the most recent
    /// changes, newest first.
    History {
        /// Config key name.
        key: String,
        /// Maximum number of history entries to return (default: 20).
        #[arg(long, default_value = "20", value_name = "N")]
        limit: usize,
    },
}

/// Subcommands for `autumn credentials`.
#[derive(Subcommand)]
pub enum CredentialsCommands {
    /// Decrypt the credentials file, open it in $VISUAL/$EDITOR, and re-encrypt on save.
    ///
    /// Falls back to `vi` on Unix or `notepad` on Windows when neither editor env var is set.
    /// The plaintext temp file is zeroed before removal.
    Edit {
        /// Environment name (controls which `config/credentials/<env>.toml.enc` is used).
        #[arg(long, default_value = "development")]
        env: String,
    },
    /// Print a summary of the decrypted credentials (keys only, values redacted by default).
    Show {
        /// Environment name.
        #[arg(long, default_value = "development")]
        env: String,
        /// Print the decrypted values instead of redacting them.
        #[arg(long)]
        reveal: bool,
    },
}
