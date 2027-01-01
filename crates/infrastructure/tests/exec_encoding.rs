
use std::{collections::BTreeMap, process::Command};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use dustterm_application::connections::{ExecRequest, ShellScriptRequest};
use dustterm_domain::connections::RemoteShellDialect;

#[allow(
    dead_code)]
#[path = "../src/connections/exec.rs"]
mod exec;

use exec::{ExecEncodingError, encode_exec_command, encode_shell_script};

fn request(program: &str, args: &[&str]) -> ExecRequest {
    ExecRequest {
        program: program.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        environment: BTreeMap::new(),
        working_directory: None,
    }
}

fn shell_script(script: &str, environment: &[(&str, &str)]) -> ShellScriptRequest {
    ShellScriptRequest {
        script: script.to_owned(),
        environment: environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    }
}

fn run_powershell(command: &str) -> Option<std::process::Output> {
    let mut process = Command::new("pwsh");
    #[cfg(windows)]
    process.creation_flags(0x0800_0000);
    process
        .args(["-NoProfile", "-NonInteractive", "-Command", command])
        .output()
        .ok()
}

fn run_fish(command: &str) -> Option<std::process::Output> {
    let mut native = Command::new("fish");
    #[cfg(windows)]
    native.creation_flags(0x0800_0000);
    if let Ok(output) = native.args(["-c", command]).output() {
        return Some(output);
    }

    let mut probe = Command::new("wsl.exe");
    #[cfg(windows)]
    probe.creation_flags(0x0800_0000);
    let available = probe
        .args(["-e", "fish", "--version"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !available {
        return None;
    }

    let mut wsl = Command::new("wsl.exe");
    #[cfg(windows)]
    wsl.creation_flags(0x0800_0000);
    wsl.args(["-e", "fish", "-c", command]).output().ok()
}

#[test]
fn powershell_preserves_shell_metacharacters_as_argument_data() {
    let request = request("Write-Output", &["$(throw 'executed'); 'quoted'"]);
    let command = encode_exec_command(&request, RemoteShellDialect::PowerShell).unwrap();
    let Some(output) = run_powershell(&command) else {
        eprintln!("pwsh is unavailable; skipping shell execution check");
        return;
    };

    assert!(output.status.success(), "encoded PowerShell command failed");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "$(throw 'executed'); 'quoted'"
    );
}

#[test]
fn powershell_preserves_native_nonzero_exit_code() {
    let request = request("cmd.exe", &["/c", "exit", "37"]);
    let command = encode_exec_command(&request, RemoteShellDialect::PowerShell).unwrap();
    let Some(output) = run_powershell(&command) else {
        eprintln!("pwsh is unavailable; skipping shell execution check");
        return;
    };
    if !cfg!(windows) {
        eprintln!("cmd.exe is unavailable on this platform; skipping native exit-code check");
        return;
    }

    assert_eq!(output.status.code(), Some(37));
}

#[test]
fn powershell_reports_missing_program_as_failure() {
    let request = request("dustterm-program-that-does-not-exist", &[]);
    let command = encode_exec_command(&request, RemoteShellDialect::PowerShell).unwrap();
    let Some(output) = run_powershell(&command) else {
        eprintln!("pwsh is unavailable; skipping shell execution check");
        return;
    };

    assert!(!output.status.success());
}

#[test]
fn option_like_program_is_rejected() {
    let request = request("-program", &[]);
    assert_eq!(
        encode_exec_command(&request, RemoteShellDialect::Posix),
        Err(ExecEncodingError::OptionLikeProgram)
    );
}

#[test]
fn raw_shell_script_without_environment_is_passed_through() {
    let request = shell_script("printf '%s\\n' user-script", &[]);
    assert_eq!(
        encode_shell_script(&request, RemoteShellDialect::Unknown),
        Ok(request.script)
    );
}

#[test]
fn powershell_shell_environment_value_is_literal() {
    let request = shell_script(
        "Write-Output $env:KERNEL_TEST_PROXY",
        &[("KERNEL_TEST_PROXY", "$(throw 'injected'); value")],
    );
    let command = encode_shell_script(&request, RemoteShellDialect::PowerShell).unwrap();
    let Some(output) = run_powershell(&command) else {
        eprintln!("pwsh is unavailable; skipping shell execution check");
        return;
    };

    assert!(output.status.success(), "encoded shell environment failed");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "$(throw 'injected'); value"
    );
}

#[test]
fn shell_environment_rejects_unknown_dialect_and_invalid_names() {
    let request = shell_script("true", &[("VALID_NAME", "value")]);
    assert_eq!(
        encode_shell_script(&request, RemoteShellDialect::Unknown),
        Err(ExecEncodingError::UnknownShellDialect)
    );
    let request = shell_script("true", &[("BAD;NAME", "value")]);
    assert_eq!(
        encode_shell_script(&request, RemoteShellDialect::Posix),
        Err(ExecEncodingError::InvalidEnvironmentName)
    );
}

#[test]
fn fish_preserves_quotes_newlines_and_unicode_as_argument_data() {
    let payload = "\u{4e2d}\u{6587}\nquote' backslash\\ ; printf DUSTTERM_INJECTED $(printf INJECTED)";
    let request = request("printf", &["<%s>\n", payload]);
    let command = encode_exec_command(&request, RemoteShellDialect::Fish).unwrap();
    let Some(output) = run_fish(&command) else {
        eprintln!("fish is unavailable; skipping shell execution check");
        return;
    };

    assert!(output.status.success(), "encoded fish command failed");
    assert_eq!(output.stdout, format!("<{payload}>\n").as_bytes());
}

#[test]
fn fish_shell_environment_stays_in_scope_and_literal() {
    let payload = "\u{4e2d}\u{6587}\nquoted' slash\\ $(printf INJECTED)";
    let request = shell_script(
        "printf '<%s>\\n' \"$DUSTTERM_TEST_VALUE\"",
        &[("DUSTTERM_TEST_VALUE", payload)],
    );
    let command = encode_shell_script(&request, RemoteShellDialect::Fish).unwrap();
    let Some(output) = run_fish(&command) else {
        eprintln!("fish is unavailable; skipping shell execution check");
        return;
    };

    assert!(output.status.success(), "encoded fish environment failed");
    assert_eq!(output.stdout, format!("<{payload}>\n").as_bytes());
}
