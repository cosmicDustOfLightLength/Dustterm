//! The signed list of files in a release.

use std::{collections::BTreeMap, fmt};

use base64::Engine as _;
use ring::signature::{ED25519, UnparsedPublicKey};

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Version(u32, u32, u32);

impl Version {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|number| {
            let digits = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| number.parse().ok())?
        });
        let version = Self(numbers.next()??, numbers.next()??, numbers.next()??);
        numbers.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Release {
    pub(super) version: Version,
    pub(super) signed: bool,
    sums: BTreeMap<String, String>,
}

impl Release {
    /// The names carry the version, so an old signed list cannot pass for a newer release.
    pub(super) fn read(sums: &[u8], signature: &[u8], key: Option<&[u8; 32]>) -> Option<Self> {
        let signed = key.is_some_and(|key| {
            UnparsedPublicKey::new(&ED25519, key)
                .verify(sums, signature)
                .is_ok()
        });
        let mut files = BTreeMap::new();
        for line in std::str::from_utf8(sums).ok()?.lines() {
            let (sum, name) = line.split_once("  ")?;
            if sum.len() != 64 || !sum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            files.insert(name.trim().to_owned(), sum.to_ascii_lowercase());
        }
        let version = files.keys().find_map(|name| {
            Version::parse(name.strip_prefix("Dustterm-")?.strip_suffix("-x64.msi")?)
        })?;
        Some(Self {
            version,
            signed,
            sums: files,
        })
    }

    pub(super) fn sum(&self, name: &str) -> Option<String> {
        self.sums.get(name).cloned()
    }
}

/// The key from a file made by `openssl pkey -pubout`; `None` when no key was made yet.
pub(super) fn public_key(pem: &str) -> Option<[u8; 32]> {
    const ED25519_HEADER: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let (_, text) = pem.split_once("-----BEGIN PUBLIC KEY-----")?;
    let (text, _) = text.split_once("-----END PUBLIC KEY-----")?;
    let text: String = text.split_whitespace().collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(text).ok()?;
    bytes.strip_prefix(&ED25519_HEADER)?.try_into().ok()
}

/// The description from the answer of the GitHub API, without its Markdown marks, because the
/// program shows plain text.
pub(super) fn notes(answer: &[u8]) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_slice(answer).ok()?;
    let text = answer.get("body")?.as_str()?.replace(['\r', '`'], "").replace("**", "");
    let lines = text.lines().map(|line| line.trim_start_matches('#').trim_start());
    Some(lines.collect::<Vec<_>>().join("\n"))
}
