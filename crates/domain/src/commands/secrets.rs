//! Finds commands with a password or a key in them, so that the history leaves them out.
//!
//! It cannot know every program. A command that is left out without need costs less than a saved
//! password, so the rules are rather too wide than too narrow.

/// Words that speak for themselves anywhere in a command.
const MARKERS: [&str; 25] = [
    "password", "passwd", "passphrase", "secret",
    "api_key", "api-key", "apikey", "private_key", "access_key", "access-key",
    "access_token", "auth_token", "--token", "x-auth-", "authorization:", "bearer ",
    "-----begin", "ssh-rsa ", "id_rsa", "id_ed25519",
    "mysql_pwd", "env:pass", "pass:",
    // The PIN and the PUK of a SIM card, typed on a serial port.
    "at+cpin=", "at+cpin2=",
];

/// Names that hold a secret when a value follows, as in `TOKEN=…`, `pass: …` or `--pass …`.
const NAMES: [&str; 6] = ["token", "pass", "pwd", "pw", "key", "psk"];

/// Beginnings of the keys that known services give out.
const KEY_BEGINNINGS: [&str; 12] = [
    "ghp_", "gho_", "ghs_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "sk-", "sk_live_", "akia",
    "eyj", "tskey-",
];
const SHORTEST_KEY: usize = 16;

/// How a program takes a password.
enum PasswordOption {
    /// Only right behind the letters: `mysql -pabc`. Alone, `-p` means that it asks.
    Attached(&'static str),
    /// Right behind the letters or as the next word: `sshpass -p abc`.
    Any(&'static str),
    /// Like `Any`, but the value also has a user name: `curl -u jan:abc`.
    WithUser(&'static str, char),
}
use PasswordOption::{Any, Attached, WithUser};

const PROGRAMS: [(&[&str], &[PasswordOption]); 9] = [
    (&["sshpass"], &[Any("-p")]),
    (
        &["mysql", "mysqldump", "mysqladmin", "mariadb", "mariadb-dump", "mariadb-admin", "mongosh", "mongo"],
        &[Attached("-p")],
    ),
    (&["docker", "podman", "nerdctl", "helm", "buildah", "skopeo", "az"], &[]),
    (&["curl", "wget"], &[WithUser("-u", ':'), WithUser("--user", ':'), WithUser("-U", ':')]),
    (&["redis-cli", "valkey-cli"], &[Any("-a")]),
    (&["smbclient", "rpcclient", "net"], &[WithUser("-U", '%')]),
    (&["plink", "pscp", "psftp"], &[Any("-pw")]),
    (&["unzip", "zip"], &[Any("-P")]),
    (&["7z", "7za", "7zr", "rar", "unrar"], &[Attached("-p")]),
];

pub(super) fn has_secret(command: &str) -> bool {
    let lower = command.to_lowercase();
    if MARKERS.iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    command
        .split(['\n', ';', '|', '&'])
        .any(|part| part_has_secret(&words(part)))
}

fn words(part: &str) -> Vec<String> {
    part.split_whitespace()
        .map(|word| word.replace(['"', '\''], ""))
        .filter(|word| !word.is_empty())
        .collect()
}

fn part_has_secret(words: &[String]) -> bool {
    words.iter().enumerate().any(|(index, word)| {
        let next = words.get(index + 1).map(String::as_str);
        looks_like_key(word) || has_url_password(word) || has_named_value(word, next)
    }) || program_gets_password(words)
}

fn looks_like_key(word: &str) -> bool {
    // A key can also stand behind a name, as in `X=ghp_…`.
    word.split(['=', ':', ',', '/', '@']).any(|piece| {
        let lower = piece.to_lowercase();
        piece.len() >= SHORTEST_KEY
            && piece.bytes().any(|byte| byte.is_ascii_digit())
            && KEY_BEGINNINGS.iter().any(|beginning| lower.starts_with(beginning))
    })
}

/// `https://jan:abc@server`
fn has_url_password(word: &str) -> bool {
    word.split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
        .and_then(|server| server.rsplit_once('@'))
        .and_then(|(user, _)| user.split_once(':'))
        .is_some_and(|(_, password)| is_value(password))
}

/// `TOKEN=abc`, `db_pass=abc`, `token: abc` and `--pass abc`, but not `bypass=1` or `--key file`.
fn has_named_value(word: &str, next: Option<&str>) -> bool {
    let (name, value) = match word.split_once(['=', ':']) {
        Some((name, "")) => (name, next.filter(|_| word.ends_with(':'))),
        Some((name, value)) => (name, Some(value)),
        None if word.starts_with("--") => (word, next.filter(|next| !next.starts_with('-'))),
        None => return false,
    };
    let name = name.to_lowercase();
    let Some(last) = name.rsplit(|letter: char| !letter.is_alphanumeric()).next() else {
        return false;
    };
    // `--key` is followed by the name of a file or by a column.
    let is_file = word.starts_with("--") && last == "key";
    !is_file && NAMES.contains(&last) && value.is_some_and(is_value)
}

fn program_gets_password(words: &[String]) -> bool {
    let Some((at, options)) = words.iter().enumerate().find_map(|(index, word)| {
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        PROGRAMS
            .iter()
            .find(|(names, _)| names.contains(&name))
            .map(|(_, options)| (index, *options))
    }) else {
        return false;
    };
    let arguments = &words[at + 1..];
    // `docker login`, `helm registry login`: `-p` is a port or a project in other commands.
    if arguments.iter().any(|word| word == "login") && finds(&Any("-p"), arguments) {
        return true;
    }
    options.iter().any(|option| finds(option, arguments))
}

fn finds(option: &PasswordOption, arguments: &[String]) -> bool {
    let (letters, separator, may_follow) = match option {
        Attached(letters) => (*letters, None, false),
        Any(letters) => (*letters, None, true),
        WithUser(letters, separator) => (*letters, Some(*separator), true),
    };
    arguments.iter().enumerate().any(|(index, word)| {
        let Some(attached) = word.strip_prefix(letters) else {
            return false;
        };
        let value = match attached {
            "" if may_follow => arguments.get(index + 1).map(String::as_str),
            "" => None,
            attached => Some(attached.trim_start_matches('=')),
        };
        match separator {
            Some(separator) => value
                .and_then(|value| value.split_once(separator))
                .is_some_and(|(_, password)| is_value(password)),
            None => value.is_some_and(is_value),
        }
    })
}

/// A variable such as `$TOKEN` or a field such as `{{token}}` is not the secret itself.
fn is_value(value: &str) -> bool {
    !value.is_empty() && !value.starts_with(['$', '%', '<', '{', '`'])
}

#[cfg(test)]
mod tests {
    use super::has_secret;

    #[test]
    fn commands_with_a_password_are_found() {
        for command in [
            "sshpass -p abc ssh root@10.0.0.1",
            "sudo /usr/bin/sshpass -pabc ssh root@10.0.0.1",
            "mysql -u root -pabc shop",
            "cd /srv && mysqldump -uroot -p'a b' shop > shop.sql",
            "token=abc123 ./deploy.sh",
            "export DB_PASS=abc",
            "curl -H 'X-Token: abc' https://example.com",
            "curl -u jan:abc https://example.com",
            "curl --user=jan:abc https://example.com",
            "git clone https://jan:abc@example.com/app.git",
            "git push https://ghp_0123456789abcdefghij@github.com/a/b",
            "docker login -u jan -p abc registry.example.com",
            "redis-cli -a abc ping",
            "smbclient //nas/music -U jan%abc",
            "plink.exe -pw abc root@10.0.0.1",
            "unzip -P abc files.zip",
            "7z x -pabc files.7z",
            "wpa_cli set_network 0 psk=abcdefgh",
            "openssl rsa -passin pass:abc -in a.pem",
            "AT+CPIN=1234",
            "echo password",
        ] {
            assert!(has_secret(command), "{command}");
        }
    }

    #[test]
    fn ordinary_commands_stay() {
        for command in [
            "mysql -u root -p shop",
            "docker run -p 8080:80 nginx",
            "docker compose -p shop up -d",
            "ssh -p 2222 root@10.0.0.1",
            "mkdir -p /srv/app",
            "curl -u jan https://example.com",
            "curl https://example.com:8443/a@b",
            "git clone git@github.com:a/b.git",
            "TOKEN=$CI_TOKEN ./deploy.sh",
            "./run --bypass=1 --compass north",
            "openssl x509 --key file.pem",
            "sort --key=2 list.txt",
            "sort --key 2 list.txt",
            "ls sk-learn-examples",
            "AT+CPIN?",
            "AT+CSQ",
            "unzip files.zip",
            "pwd",
        ] {
            assert!(!has_secret(command), "{command}");
        }
    }
}
