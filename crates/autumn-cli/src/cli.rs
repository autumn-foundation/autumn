//! The command line: its argument types and the dispatch that runs them.

mod api_args;
mod audit_args;
mod commands;
mod data_args;
mod db_args;
mod edge_args;
mod fleet_args;
mod generate_args;
mod migrate_args;
mod ops_args;
mod plugin_args;
mod project_args;
mod release_args;
mod run;
mod run_generate;
mod run_helpers;
mod serve_args;
mod site_args;
mod webhook_flag_args;

pub use self::commands::Cli;
pub use self::run::run_command;
pub use self::run_helpers::resolve_cwd;

// The root `tests` module reads these.
#[cfg(test)]
pub use self::api_args::{ContractsSubcommands, OpenApiSubcommands};
#[cfg(test)]
pub use self::audit_args::{CheckSubcommands, PostureSubcommands, RoutesSubcommands};
#[cfg(test)]
pub use self::commands::Commands;
#[cfg(test)]
pub use self::db_args::{DbCommands, OffsiteCommands};
#[cfg(test)]
pub use self::edge_args::{EdgeCommands, JobsSubcommands};
#[cfg(test)]
pub use self::fleet_args::ShardSubcommand;
#[cfg(test)]
pub use self::generate_args::GenerateCommands;
#[cfg(test)]
pub use self::migrate_args::MigrateCommands;
#[cfg(test)]
pub use self::ops_args::{
    CanaryCommands, DrainCommands, LoadShedCommands, LogsCommands, MaintenanceCommands,
    ScheduleCommands, SloCommands,
};
#[cfg(test)]
pub use self::plugin_args::{IndexSubcommands, PluginSubcommands};
#[cfg(test)]
pub use self::project_args::{ConfigCommands, CredentialsCommands};
#[cfg(test)]
pub use self::release_args::{DeployCommands, ReleaseCommands};
#[cfg(test)]
pub use self::run_helpers::db_retention_mode;
#[cfg(test)]
pub use self::serve_args::{ServeCommands, normalize_pin};
#[cfg(test)]
pub use self::site_args::{
    A11ySubcommands, CacheSubcommands, I18nSubcommands, SchemaOrgSubcommands,
};
#[cfg(test)]
pub use self::webhook_flag_args::{ExperimentsCommands, FlagsCommands, TokenCommands};
