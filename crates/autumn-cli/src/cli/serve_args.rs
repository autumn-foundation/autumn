//! Arguments of `serve`.

use clap::Subcommand;

use crate::{serve, service};

/// Lifecycle subcommands for `autumn serve`.
#[derive(Subcommand)]
pub enum ServeCommands {
    /// Stop the running daemon (graceful drain, then force-kill on timeout).
    Stop,
    /// Report whether the daemon is running and where it is reachable.
    Status,
    /// Stop the daemon (if running) and start it again in the background.
    Restart,
    /// Windows only: build the app and register it as a Windows service that
    /// starts at boot and restarts after a crash.
    ///
    /// The service runs the same app `--daemon` runs and leaves the same
    /// pidfile, address file and logs, so `autumn serve status` and
    /// `autumn serve stop` keep working against it. It is an ordinary entry in
    /// `services.msc` and `sc.exe`.
    InstallService,
    /// Windows only: stop the registered service, deregister it, and remove the
    /// daemon's state. The managed-Postgres data directory is kept.
    UninstallService,
    /// Internal: run as the Windows Service Control Manager's hosted process.
    ///
    /// Registered as the service's command line by `install-service`; running it
    /// by hand does nothing useful.
    #[command(hide = true)]
    RunService {
        /// Path to the record `install-service` wrote.
        #[arg(long = "service-record")]
        service_record: Option<std::path::PathBuf>,
    },
}

impl ServeCommands {
    /// The Windows-service journey this subcommand selects, if any. These
    /// build and register rather than start, so they never reach `serve::run`.
    pub const fn service_action(&self) -> Option<service::ServiceAction> {
        match self {
            Self::InstallService => Some(service::ServiceAction::Install),
            Self::UninstallService => Some(service::ServiceAction::Uninstall),
            Self::RunService { .. } => Some(service::ServiceAction::Run),
            Self::Stop | Self::Status | Self::Restart => None,
        }
    }

    /// The daemon lifecycle action this subcommand selects, if any.
    pub const fn lifecycle_action(&self) -> Option<serve::ServeAction> {
        match self {
            Self::Stop => Some(serve::ServeAction::Stop),
            Self::Status => Some(serve::ServeAction::Status),
            Self::Restart => Some(serve::ServeAction::Restart),
            Self::InstallService | Self::UninstallService | Self::RunService { .. } => None,
        }
    }
}

/// Normalize a repeated/comma-separated `--pin` into what the app parses.
///
/// No `--pin` at all leaves `AUTUMN_JOBS__PIN` untouched so the child reads
/// `[jobs] pin` from its own config; `--pin ""` is a deliberate unpin and must
/// stay distinguishable from that, so presence is carried by the `Option`, not
/// by the list being non-empty. Trimming and dropping blanks here means the pin
/// `serve restart` recovers and the pin the app parses are the same list.
pub fn normalize_pin(pin: &[String]) -> Option<Vec<String>> {
    (!pin.is_empty()).then(|| {
        pin.iter()
            .map(|q| q.trim())
            .filter(|q| !q.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// Parse `autumn serve --role`: a built-in role or a `[roles.<name>]` preset
/// name (#3543). Returns the canonical name, which is forwarded to the app
/// binary via `AUTUMN_ROLE`. The app checks that a preset is declared.
pub fn parse_serve_role(value: &str) -> Result<String, String> {
    value
        .parse::<autumn_web::config::RoleName>()
        .map(|name| name.as_str().to_owned())
        .map_err(|err| err.to_string())
}
