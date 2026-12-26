//! Arguments of `data`.

use clap::Subcommand;

use crate::data_capsule;

/// Subcommands for `autumn data`.
#[derive(Subcommand)]
pub enum DataCommands {
    /// Export all rows of a model to a CSV file.
    ///
    /// Calls `GET {url}/{model}/export.csv` on the running application.
    /// The admin plugin must be mounted and the model must support CSV export.
    ///
    /// # Examples
    ///
    ///   autumn data export posts --out posts.csv
    ///   autumn data export posts --out posts.csv --url <http://localhost:3000/admin>
    #[command(verbatim_doc_comment)]
    Export {
        /// Model slug (e.g. `posts`, `users`).
        model: String,
        /// Admin prefix URL including the mount path (e.g. `http://host/admin`).
        #[arg(short, long, default_value = "http://localhost:3000/admin")]
        url: String,
        /// Output file path (defaults to `<model>.csv`).
        #[arg(short, long, value_name = "FILE")]
        out: Option<String>,
        /// Free-text search forwarded as `?q=<text>` to the admin export
        /// endpoint. The admin model's `list` implementation must honour the
        /// `search` field; use `filter.<field>=<value>` query params for
        /// exact field filtering.
        #[arg(long, value_name = "TEXT")]
        search: Option<String>,
        /// Raw `Cookie` header value for authenticated admin installs.
        /// Copy from browser dev tools, e.g. `autumn_session=abc123`.
        #[arg(long, value_name = "COOKIE")]
        cookie: Option<String>,
    },
    /// Import rows from a CSV file into a model.
    ///
    /// Calls `POST {url}/{model}/import` on the running application with the
    /// CSV file as a multipart upload.  The admin plugin must be mounted and
    /// the model must have `supports_csv_import()` returning `true`.
    ///
    /// # Examples
    ///
    ///   autumn data import posts --in posts.csv
    ///   autumn data import posts --in posts.csv --dry-run
    ///   autumn data import posts --in posts.csv --upsert-by id
    #[command(verbatim_doc_comment)]
    Import {
        /// Model slug (e.g. `posts`, `users`).
        model: String,
        /// Admin prefix URL including the mount path (e.g. `http://host/admin`).
        #[arg(short, long, default_value = "http://localhost:3000/admin")]
        url: String,
        /// Path to the CSV file to import.
        #[arg(short = 'i', long = "in", value_name = "FILE")]
        input: String,
        /// Validate rows but do not write to the database.
        #[arg(long)]
        dry_run: bool,
        /// Column to use as the upsert key (enables upsert mode).
        #[arg(long, value_name = "COL")]
        upsert_by: Option<String>,
        /// Raw `Cookie` header value for authenticated admin installs.
        /// Copy from browser dev tools, e.g. `autumn_session=abc123`.
        #[arg(long, value_name = "COOKIE")]
        cookie: Option<String>,
    },
    /// Export, import, or verify a portable data capsule.
    ///
    /// A capsule holds all data of one subject: records, a manifest, blobs,
    /// a signature, and an offline HTML viewer. The app runs the command with
    /// its own models, database, and `[security.signing_secret]`.
    ///
    /// # Examples
    ///
    ///   autumn data capsule export --subject 42 --out ./capsule-42
    ///   autumn data capsule verify ./capsule-42
    ///   autumn data capsule import ./capsule-42
    #[command(subcommand, verbatim_doc_comment)]
    Capsule(DataCapsuleCommands),
}

/// Options shared by the `autumn data capsule` subcommands.
#[derive(clap::Args)]
pub struct CapsuleRunArgs {
    /// Package to run (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to run (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Profile forwarded to the app binary via `AUTUMN_ENV`.
    #[arg(long, default_value = "dev")]
    pub profile: String,
    /// Print the raw JSON report.
    #[arg(long)]
    pub json: bool,
}

/// Subcommands for `autumn data capsule`.
#[derive(Subcommand)]
pub enum DataCapsuleCommands {
    /// Write a signed capsule with all data of one subject.
    Export {
        /// The subject id (for example a user id).
        #[arg(long)]
        subject: String,
        /// The output directory. It must not exist, or must be empty.
        #[arg(long, value_name = "DIR")]
        out: String,
        #[command(flatten)]
        run: CapsuleRunArgs,
    },
    /// Verify a capsule, then import its records and blobs.
    Import {
        /// The capsule directory.
        path: String,
        /// Allow import on a profile that is not `dev` or `test`.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        run: CapsuleRunArgs,
    },
    /// Check the signature and every file hash of a capsule.
    Verify {
        /// The capsule directory.
        path: String,
        #[command(flatten)]
        run: CapsuleRunArgs,
    },
}

/// Dispatch `autumn data capsule`.
pub fn run_data_capsule(command: DataCapsuleCommands) -> Result<(), crate::exit::Exit> {
    let (action, path, force, run) = match command {
        DataCapsuleCommands::Export { subject, out, run } => (
            data_capsule::CapsuleAction::Export { subject },
            out,
            false,
            run,
        ),
        DataCapsuleCommands::Import { path, force, run } => {
            (data_capsule::CapsuleAction::Import, path, force, run)
        }
        DataCapsuleCommands::Verify { path, run } => {
            (data_capsule::CapsuleAction::Verify, path, false, run)
        }
    };
    data_capsule::run(&data_capsule::CapsuleOptions {
        package: run.package.as_deref(),
        bin: run.bin.as_deref(),
        profile: &run.profile,
        action,
        path: &path,
        force,
        json: run.json,
    })
}
