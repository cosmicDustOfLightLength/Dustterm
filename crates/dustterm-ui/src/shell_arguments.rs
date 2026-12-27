//! Quotes one command argument for a known shell.

use dustterm_domain::connections::RemoteShellDialect;

pub(crate) fn quote_shell_argument(value: &str, dialect: RemoteShellDialect) -> Option<String> {
    match dialect {
        RemoteShellDialect::Posix => Some(format!("'{}'", value.replace('\'', "'\\''"))),
        RemoteShellDialect::Fish => {
            let escaped = value.replace('\\', "\\\\").replace('\'', "\\'");
            Some(format!("'{escaped}'"))
        }
        RemoteShellDialect::PowerShell => Some(format!("'{}'", value.replace('\'', "''"))),
        RemoteShellDialect::Unknown => None,
    }
}
