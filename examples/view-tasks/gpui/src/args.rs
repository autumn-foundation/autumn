//! The command line.

use std::path::PathBuf;

use autumn_ui::tokens::inspect::Scheme;

/// The URL the client opens when none is given.
pub const DEFAULT_URL: &str = "http://127.0.0.1:3000/";

/// The usage text `--help` prints.
pub const USAGE: &str = "\
view-tasks-gpui: a native client that draws the screens an Autumn app sends.

USAGE:
    view-tasks-gpui [--url <url>] [--dark]
    view-tasks-gpui --json-file <path> [--dark]

OPTIONS:
    --url <url>         The screen to open, an http:// URL [default: http://127.0.0.1:3000/]
    --json-file <path>  Draw a View from a JSON file, with no server. Clicks are logged.
    --dark              Use the dark side of the color tokens.
    -h, --help          Print this text.
";

/// Where the screens come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An Autumn app, starting at this URL.
    Server(String),
    /// A JSON file holding one View.
    File(PathBuf),
}

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Open a window.
    Run {
        /// Where the screens come from.
        source: Source,
        /// The color scheme.
        scheme: Scheme,
    },
    /// Print [`USAGE`] and exit.
    Help,
}

/// Read the arguments, without the program name.
///
/// # Errors
///
/// A message for an unknown flag, a flag missing its value, a repeated
/// source, or `--url` given with `--json-file`.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let mut url = None;
    let mut file = None;
    let mut scheme = Scheme::Light;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--dark" => scheme = Scheme::Dark,
            "--url" => set_once(&mut url, "--url", args.next())?,
            "--json-file" => set_once(&mut file, "--json-file", args.next())?,
            other => {
                if let Some(value) = other.strip_prefix("--url=") {
                    set_once(&mut url, "--url", Some(value.to_owned()))?;
                } else if let Some(value) = other.strip_prefix("--json-file=") {
                    set_once(&mut file, "--json-file", Some(value.to_owned()))?;
                } else {
                    return Err(format!("unknown argument {other:?}; see --help"));
                }
            }
        }
    }
    let source = match (url, file) {
        (Some(_), Some(_)) => return Err("give --url or --json-file, not both".to_owned()),
        (_, Some(file)) => Source::File(PathBuf::from(file)),
        (url, None) => Source::Server(url.unwrap_or_else(|| DEFAULT_URL.to_owned())),
    };
    Ok(Command::Run { source, scheme })
}

fn set_once(slot: &mut Option<String>, flag: &str, value: Option<String>) -> Result<(), String> {
    let value = value
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{flag} needs a value"))?;
    if slot.replace(value).is_some() {
        return Err(format!("{flag} is given twice"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(|a| (*a).to_owned()))
    }

    #[test]
    fn no_arguments_open_the_default_url_in_light() {
        assert_eq!(
            run(&[]),
            Ok(Command::Run {
                source: Source::Server(DEFAULT_URL.into()),
                scheme: Scheme::Light
            })
        );
    }

    #[test]
    fn url_file_and_dark_are_read_in_both_forms() {
        assert_eq!(
            run(&["--url", "http://localhost:8080/", "--dark"]),
            Ok(Command::Run {
                source: Source::Server("http://localhost:8080/".into()),
                scheme: Scheme::Dark
            })
        );
        assert_eq!(
            run(&["--json-file=screen.json"]),
            Ok(Command::Run {
                source: Source::File("screen.json".into()),
                scheme: Scheme::Light
            })
        );
        assert_eq!(run(&["--dark", "-h"]), Ok(Command::Help));
    }

    #[test]
    fn bad_command_lines_are_refused_with_a_reason() {
        for (args, needle) in [
            (&["--url"][..], "needs a value"),
            (&["--url="][..], "needs a value"),
            (&["--url", "a", "--url", "b"][..], "twice"),
            (&["--url", "a", "--json-file", "b"][..], "not both"),
            (&["--verbose"][..], "unknown argument"),
        ] {
            let err = run(args).expect_err("refused");
            assert!(err.contains(needle), "{args:?}: {err}");
        }
    }
}
