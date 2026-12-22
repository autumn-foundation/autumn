//! How a failed `autumn` command ends the process.
//!
//! A command returns `Err(Exit)`, or a module error that converts into one,
//! up to `main`. `main` is the one place that prints the last message and
//! calls [`std::process::exit`]. A command can then clean up on the way out,
//! and a test can call it and look at the error instead of losing the test
//! process.

use std::fmt;
use std::process::ExitStatus;

/// The exit code and the last stderr message of a failed command.
#[derive(Debug)]
#[must_use]
pub struct Exit {
    code: i32,
    message: Option<String>,
}

impl Exit {
    /// Exit 1 and print `message` on stderr.
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: Some(message.into()),
        }
    }

    /// Exit with `code` and print nothing more. Use it when the command has
    /// already told the user why it failed.
    pub const fn silent(code: i32) -> Self {
        Self {
            code,
            message: None,
        }
    }

    /// `Ok` for a command that returned 0, else a silent exit with its code.
    /// Use it for a command that reports its own failure and returns a code.
    pub const fn check(code: i32) -> Result<(), Self> {
        if code == 0 {
            Ok(())
        } else {
            Err(Self::silent(code))
        }
    }

    /// Exit with the code a child process ended with. A child that a signal
    /// killed has no code, so this gives 1.
    pub fn child(status: ExitStatus) -> Self {
        Self::silent(status.code().unwrap_or(1))
    }

    /// The same exit, with `code` in place of its code.
    pub const fn with_code(mut self, code: i32) -> Self {
        self.code = code;
        self
    }

    /// The same exit, with `message` printed on stderr.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// The process exit code.
    #[must_use]
    pub const fn code(&self) -> i32 {
        self.code
    }

    /// The message still to print on stderr, if any.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Print the message on stderr and return the code. Use it in a command
    /// that ends with a code of its own, to report a failure it called into.
    pub fn report(self) -> i32 {
        if let Some(message) = self.message() {
            eprintln!("{message}");
        }
        self.code
    }

    /// Print the message and end the process.
    ///
    /// `main` calls this. Until a caller returns `Result`, it calls this
    /// through [`OrExit::or_exit`].
    #[allow(clippy::exit)]
    pub fn terminate(self) -> ! {
        std::process::exit(self.report())
    }
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(message) => f.write_str(message),
            None => write!(f, "exit code {}", self.code),
        }
    }
}

impl std::error::Error for Exit {}

/// Ends the process on `Err`, for a caller that does not return `Result` yet.
///
/// Each call is a caller still to convert: it should return its error.
pub trait OrExit<T> {
    /// The `Ok` value, or the end of the process.
    fn or_exit(self) -> T;
}

impl<T, E: Into<Exit>> OrExit<T> for Result<T, E> {
    fn or_exit(self) -> T {
        self.unwrap_or_else(|error| error.into().terminate())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_passes_zero_and_carries_any_other_code() {
        assert!(Exit::check(0).is_ok());
        let exit = Exit::check(3).expect_err("a non-zero code fails");
        assert_eq!((exit.code(), exit.message()), (3, None));
    }

    #[test]
    fn failure_exits_1_with_its_message() {
        let exit = Exit::failure("\u{2717} Compilation failed");
        assert_eq!(exit.code(), 1);
        assert_eq!(exit.message(), Some("\u{2717} Compilation failed"));
        assert_eq!(exit.to_string(), "\u{2717} Compilation failed");
    }

    #[test]
    fn silent_has_no_message() {
        let exit = Exit::silent(3);
        assert_eq!(exit.code(), 3);
        assert_eq!(exit.message(), None);
        assert_eq!(exit.to_string(), "exit code 3");
    }

    #[test]
    fn with_code_and_with_message_replace_each_part() {
        let exit = Exit::silent(2).with_message("bad flag").with_code(4);
        assert_eq!(exit.code(), 4);
        assert_eq!(exit.message(), Some("bad flag"));
    }

    #[cfg(unix)]
    #[test]
    fn child_keeps_the_child_code() {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(Exit::child(ExitStatus::from_raw(7 << 8)).code(), 7);
    }

    #[cfg(unix)]
    #[test]
    fn child_killed_by_a_signal_exits_1() {
        use std::os::unix::process::ExitStatusExt as _;
        // A raw wait status of 9 is "killed by SIGKILL": no exit code.
        assert_eq!(Exit::child(ExitStatus::from_raw(9)).code(), 1);
    }

    #[test]
    fn or_exit_returns_the_ok_value() {
        let ok: Result<u8, Exit> = Ok(5);
        assert_eq!(ok.or_exit(), 5);
    }
}
