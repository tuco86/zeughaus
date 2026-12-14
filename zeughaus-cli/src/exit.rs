//! What every `zh` command ends with: its answer on stdout, or a failure on
//! stderr, and the exit code.
//!
//! One table of exit codes for every command, so that a script tells the
//! cases apart the same way whatever it ran: the reason of a failure is
//! classified once, where it arises, and travels as a [`Failure`] to `main`,
//! which reports it.

use std::fmt;
use std::process::ExitCode;

use serde_json::Value;

/// The exit codes of `zh`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Done = 0,
    Failed = 1,
    /// The command line was wrong; clap exits with it too.
    Usage = 2,
    NotFound = 3,
    /// No CI or host is configured, it could not be reached, it refused the
    /// exchange, or it did not answer in time.
    NoAnswer = 4,
    /// A job a wait follows reached a multiple of its expected time.
    Late = 5,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(exit as u8)
    }
}

/// What a command answers: the text stdout shows, the one JSON value
/// `--json` prints instead, and the exit code.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub text: String,
    pub json: Value,
    pub exit: Exit,
    /// The text is printed as it is, without the line end every other
    /// answer ends with.
    pub bare: bool,
}

impl Answer {
    pub fn new(text: impl Into<String>, json: Value) -> Answer {
        Answer {
            text: text.into(),
            json,
            exit: Exit::Done,
            bare: false,
        }
    }

    pub fn exiting(mut self, exit: Exit) -> Answer {
        self.exit = exit;
        self
    }

    pub fn bare(mut self) -> Answer {
        self.bare = true;
        self
    }

    /// Writes the answer to stdout, its JSON value with `json`; the exit
    /// code to end with. An empty text prints nothing.
    pub fn print(&self, json: bool) -> ExitCode {
        if json {
            println!("{}", self.json);
        } else if self.bare {
            print!("{}", self.text);
        } else {
            let text = self.text.trim_end_matches('\n');
            if !text.is_empty() {
                println!("{text}");
            }
        }
        self.exit.into()
    }
}

/// A command that ended without its answer: the exit code, what stderr
/// says, and what the user can do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub exit: Exit,
    pub message: String,
    pub hint: Option<String>,
}

impl Failure {
    pub fn new(exit: Exit, message: impl Into<String>) -> Failure {
        Failure {
            exit,
            message: message.into(),
            hint: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Failure {
        Failure::new(Exit::Failed, message)
    }

    pub fn usage(message: impl Into<String>) -> Failure {
        Failure::new(Exit::Usage, message)
    }

    pub fn not_found(message: impl Into<String>) -> Failure {
        Failure::new(Exit::NotFound, message)
    }

    pub fn no_answer(message: impl Into<String>) -> Failure {
        Failure::new(Exit::NoAnswer, message)
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Failure {
        self.hint = Some(hint.into());
        self
    }
}

/// Every error that is not classified where it arises is a failure of the
/// command itself.
impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure::failed(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Failure {
        Failure::failed(message)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Writes `error: <message>` and, when there is one, `hint: <hint>` to
/// stderr; the exit code to end with.
pub fn report(failure: &Failure) -> ExitCode {
    eprintln!("error: {}", failure.message);
    if let Some(hint) = &failure.hint {
        eprintln!("hint: {hint}");
    }
    failure.exit.into()
}
