
use super::{RemoteShellDialect, encode_managed_shell_command};

#[test]
fn posix_single_line_keeps_text_readable_and_quoted() {
    let command = "export ALL_PROXY='socks5h://127.0.0.1:1080'; x='$(unexpected)'";
    let encoded = encode_managed_shell_command(command, RemoteShellDialect::Posix)
        .expect("POSIX command is supported");
    assert!(encoded.starts_with("eval '"));
    assert!(encoded.contains("socks5h://127.0.0.1:1080"));
    assert!(encoded.contains("$(unexpected)"));
    assert!(!encoded.contains("\\145\\170\\160"));
    assert!(!encoded.bytes().any(|byte| byte.is_ascii_control()));
}

fn posix_probe_commands() -> [&'static str; 3] {
    [
        "DUSTTERM_VALUE='\u{4e16}\u{754c}\\quoted $(printf wrong)' ; false",
        "DUSTTERM_VALUE='\u{4e16}\u{754c}\\quoted $(printf wrong)'\nDUSTTERM_OTHER='a\tb'\nfalse",
        "DUSTTERM_VALUE='\u{4e16}\u{754c}\\quoted $(printf wrong)'\nDUSTTERM_OTHER='a\u{85}b'\nfalse",
    ]
}

fn posix_probe(command: &str) -> String {
    let encoded = encode_managed_shell_command(command, RemoteShellDialect::Posix)
        .expect("POSIX command is supported");
    assert!(!encoded.bytes().any(|byte| byte.is_ascii_control()));
    format!(
        "{encoded}; result=$?; printf '%s|%s\\n' \"$DUSTTERM_VALUE\" \"${{DUSTTERM_OTHER-unset}}\"; exit \"$result\""
    )
}

#[cfg(unix)]
#[test]
fn posix_shell_preserves_scope_text_and_exit_status() {
    use std::process::Command;

    for shell in ["bash", "zsh"] {
        if Command::new(shell).arg("--version").output().is_err() {
            continue;
        }
        for (index, command) in posix_probe_commands().into_iter().enumerate() {
            let probe = posix_probe(command);
            let output = Command::new(shell)
                .args(["-c", &probe])
                .output()
                .expect("run isolated shell");
            assert_eq!(output.status.code(), Some(1), "{shell}");
            assert_eq!(
                String::from_utf8(output.stdout).expect("UTF-8 output"),
                match index {
                    0 => "\u{4e16}\u{754c}\\quoted $(printf wrong)|unset\n",
                    1 => "\u{4e16}\u{754c}\\quoted $(printf wrong)|a\tb\n",
                    _ => "\u{4e16}\u{754c}\\quoted $(printf wrong)|a\u{85}b\n",
                },
                "{shell}"
            );
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "requires an isolated WSL distribution with bash and zsh"]
fn posix_encoding_runs_in_wsl_shells() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use base64::Engine as _;
    for shell in ["bash", "zsh"] {
        for (index, command) in posix_probe_commands().into_iter().enumerate() {
            let probe = posix_probe(command);
            let payload = base64::engine::general_purpose::STANDARD.encode(probe.as_bytes());
            let launch = format!("echo {payload} | base64 -d | {shell}");
            let output = Command::new("wsl.exe")
                .creation_flags(0x0800_0000)
                .args(["--exec", "sh", "-c", &launch])
                .output()
                .expect("run isolated WSL shell");
            assert_eq!(output.status.code(), Some(1), "{shell}");
            assert_eq!(
                String::from_utf8(output.stdout).expect("UTF-8 output"),
                match index {
                    0 => "\u{4e16}\u{754c}\\quoted $(printf wrong)|unset\n",
                    1 => "\u{4e16}\u{754c}\\quoted $(printf wrong)|a\tb\n",
                    _ => "\u{4e16}\u{754c}\\quoted $(printf wrong)|a\u{85}b\n",
                },
                "{shell}"
            );
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "requires WSL with bash and python3"]
fn posix_encoding_runs_in_wsl_bash_pty() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use base64::Engine as _;
    let command = format!(
        "DUSTTERM_VALUE='\u{4e16}\u{754c}\\quoted $(printf wrong)'; : '{}'; false",
        "x".repeat(5000)
    );
    let encoded = encode_managed_shell_command(&command, RemoteShellDialect::Posix)
        .expect("POSIX command is supported");
    assert!(encoded.len() > 4096);
    let harness = r#"
import base64, os, pty, select, signal, sys, time
pid, fd = pty.fork()
if pid == 0:
    os.environ['PS1'] = 'DUSTTERM_PTY_READY> '
    os.execvp('bash', ['bash', '--noprofile', '--norc', '-i'])
def read_until(marker):
    data = bytearray()
    deadline = time.monotonic() + 15
    while marker not in data and time.monotonic() < deadline:
        ready, _, _ = select.select([fd], [], [], max(0, deadline - time.monotonic()))
        if ready:
            data.extend(os.read(fd, 65536))
    return bytes(data)
try:
    if b'DUSTTERM_PTY_READY> ' not in read_until(b'DUSTTERM_PTY_READY> '):
        raise RuntimeError('Bash prompt did not arrive')
    tail = b'; result=$?; printf "\\036DUSTTERM_DONE:%s:%s\\037" "$result" "$DUSTTERM_VALUE"'
    os.write(fd, base64.b64decode(sys.argv[1]) + tail + b'\r')
    expected = '\x1eDUSTTERM_DONE:1:\u4e16\u754c\\quoted $(printf wrong)\x1f'.encode()
    output = read_until(b'\x1f')
    if expected not in output or b'\\145\\170\\160' in output:
        raise RuntimeError('long command changed scope, status or output encoding')
    print('isolated Bash PTY passed')
finally:
    os.close(fd)
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    try: os.waitpid(pid, 0)
    except ChildProcessError: pass
"#;
    let engine = &base64::engine::general_purpose::STANDARD;
    let harness = engine.encode(harness.as_bytes());
    let command = engine.encode(encoded.as_bytes());
    let launch = format!("echo {harness} | base64 -d | python3 - {command}");
    let output = Command::new("wsl.exe")
        .creation_flags(0x0800_0000)
        .args(["--exec", "sh", "-c", &launch])
        .output()
        .expect("run isolated WSL PTY");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("isolated Bash PTY passed"));
}
