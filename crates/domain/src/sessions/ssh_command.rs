//! First command of an SSH session; arguments stay separate.

use std::fmt;

#[derive(Clone, Eq, PartialEq)]
pub enum SshInitialCommand {
    Shell(String),
    Process { program: String, args: Vec<String> },
}

impl fmt::Debug for SshInitialCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shell(_) => formatter.debug_tuple("Shell").field(&"[redacted]").finish(),
            Self::Process { args, .. } => formatter
                .debug_struct("Process")
                .field("program", &"[redacted]")
                .field("argument_count", &args.len())
                .finish(),
        }
    }
}
