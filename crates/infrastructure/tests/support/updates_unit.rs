use std::{collections::BTreeMap, fs};

use ring::signature::{Ed25519KeyPair, KeyPair as _};

use super::*;

/// Files of a pretend server, by the last part of the address.
#[derive(Default)]
struct Server(Mutex<BTreeMap<String, Vec<u8>>>);

#[async_trait]
impl Fetch for Server {
    async fn fetch(&self, url: &str, target: &Path, _limit: u64) -> AppResult<()> {
        let name = url.rsplit('/').next().unwrap();
        let files = self.0.lock().unwrap();
        let bytes = files
            .get(name)
            .ok_or_else(|| AppError::not_found("The file is not in the release"))?;
        fs::write(target, bytes).unwrap();
        Ok(())
    }
}

impl Server {
    fn put(&self, name: &str, bytes: impl Into<Vec<u8>>) {
        self.0.lock().unwrap().insert(name.to_owned(), bytes.into());
    }
}

fn key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap()
}

/// Puts a signed release on the server.
fn publish(server: &Server, version: &str) {
    let name = format!("Dustterm-{version}-x64.msi");
    let program = format!("installer {version}").into_bytes();
    let sums = format!(
        "{}  {name}\n{}  Dustterm-{version}-x64-portable.zip\n",
        crate::encode_lower_hex(&Sha256::digest(&program)),
        "0".repeat(64),
    );
    server.put(&name, program);
    server.put(SIGNATURE, key().sign(sums.as_bytes()).as_ref());
    server.put(SUMS, sums);
    server.put("latest", r####"{"body":"### Added\r\n\r\n- **Faster** `RX` lamps\r\n- Fixed colours"}"####);
}

fn updates(folder: &Path, server: &Arc<Server>) -> GithubUpdates {
    GithubUpdates {
        folder: folder.join("updates"),
        installation: Installation::Installer,
        current: Version::parse("0.1.0").unwrap(),
        key: Some(key().public_key().as_ref().try_into().unwrap()),
        fetch: server.clone(),
        found: Mutex::default(),
        ready: Mutex::default(),
    }
}

async fn check(updates: &GithubUpdates, now: bool) -> Option<AvailableUpdate> {
    updates.check(now, CancellationToken::new()).await.unwrap()
}

async fn download(updates: &GithubUpdates) -> AppResult<()> {
    updates
        .download(DownloadProgress::default(), CancellationToken::new())
        .await
}

#[tokio::test]
async fn a_newer_signed_release_is_downloaded_and_checked() {
    let folder = tempfile::tempdir().unwrap();
    let server = Arc::new(Server::default());
    let updates = updates(folder.path(), &server);

    publish(&server, "0.1.0");
    assert_eq!(check(&updates, true).await, None);
    assert!(download(&updates).await.is_err());

    // The answer is remembered for a day; asking by hand looks again.
    publish(&server, "0.2.0");
    assert_eq!(check(&updates, false).await, None);
    let found = check(&updates, true).await.unwrap();
    assert_eq!(found.version, "0.2.0");
    assert_eq!(found.notes, "Added\n\n- Faster RX lamps\n- Fixed colours");
    assert!(found.can_install);

    assert!(updates.install_after_exit().is_err());
    download(&updates).await.unwrap();
    assert!(updates.ready.lock().unwrap().is_some());
}

#[tokio::test]
async fn nothing_without_a_valid_signature_is_installed() {
    let folder = tempfile::tempdir().unwrap();
    let server = Arc::new(Server::default());
    let updates = updates(folder.path(), &server);
    publish(&server, "0.2.0");

    let mut changed = server.0.lock().unwrap()[SUMS].clone();
    changed[0] = if changed[0] == b'a' { b'b' } else { b'a' };
    server.put(SUMS, changed);
    assert!(!check(&updates, true).await.unwrap().can_install);
    assert!(download(&updates).await.is_err());

    // An older signature that is still in the folder does not help an unsigned release.
    publish(&server, "0.2.0");
    assert!(check(&updates, true).await.unwrap().can_install);
    server.0.lock().unwrap().remove(SIGNATURE);
    assert!(!check(&updates, true).await.unwrap().can_install);

    // The list is right, but the file is another one.
    publish(&server, "0.2.0");
    assert!(check(&updates, true).await.unwrap().can_install);
    server.put("Dustterm-0.2.0-x64.msi", "something else");
    assert!(download(&updates).await.is_err());
    assert!(updates.ready.lock().unwrap().is_none());
    assert!(!folder.path().join("updates/Dustterm-0.2.0-x64.msi").exists());
}

#[tokio::test]
async fn a_program_built_by_hand_only_shows_the_new_version() {
    let folder = tempfile::tempdir().unwrap();
    let server = Arc::new(Server::default());
    let mut updates = updates(folder.path(), &server);
    updates.installation = Installation::Other;
    publish(&server, "0.2.0");
    assert!(!updates.checks_by_itself());
    assert!(!check(&updates, true).await.unwrap().can_install);
}

#[test]
fn versions_are_compared_as_numbers() {
    let version = |text| Version::parse(text);
    assert!(version("0.10.0") > version("0.9.9"));
    assert!(version("1.0.0") > version("0.10.0"));
    for wrong in ["", "1", "1.2", "1.2.3.4", "1.2.x", "+1.2.3", "1..2", "v1.2.3"] {
        assert_eq!(version(wrong), None, "{wrong}");
    }
}

#[test]
fn the_key_and_the_signature_made_by_openssl_are_understood() {
    // openssl genpkey -algorithm ed25519 | openssl pkey -pubout; openssl pkeyutl -sign -rawin
    let pem = include_str!("update-key-example.pem");
    let key = public_key(pem).unwrap();
    let sums = include_bytes!("update-key-example.txt");
    let signature = include_bytes!("update-key-example.sig");
    assert!(Release::read(sums, signature, Some(&key)).unwrap().signed);
    assert!(!Release::read(sums, &signature[1..], Some(&key)).unwrap().signed);
    assert!(!Release::read(sums, signature, None).unwrap().signed);
    assert_eq!(public_key("No update key has been made yet"), None);
}

#[test]
fn the_portable_version_keeps_the_data() {
    let folder = tempfile::tempdir().unwrap();
    let (old, new) = (folder.path().join("old"), folder.path().join("new"));
    let program = format!("dustterm{}", std::env::consts::EXE_SUFFIX);
    for (place, text) in [(&old, "old"), (&new, "new")] {
        fs::create_dir_all(place.join("dustterm-data")).unwrap();
        fs::write(place.join(&program), text).unwrap();
        fs::write(place.join("README.md"), text).unwrap();
        fs::write(place.join("dustterm-data/settings.toml"), text).unwrap();
    }
    installation::replace_files_for_test(&new, &old.join(&program)).unwrap();
    let read = |name: &str| fs::read_to_string(old.join(name)).unwrap();
    assert_eq!(read(&program), "new");
    assert_eq!(read("README.md"), "new");
    assert_eq!(read("dustterm-data/settings.toml"), "old");
    assert_eq!(fs::read_dir(&old).unwrap().count(), 3);
}

#[test]
fn each_way_of_installing_has_its_own_file() {
    let version = Version::parse("0.2.10").unwrap();
    for (installation, name) in [
        (Installation::Installer, Some("Dustterm-0.2.10-x64.msi")),
        (Installation::Setup, Some("Dustterm-0.2.10-x64-setup.exe")),
        (Installation::Portable, Some("Dustterm-0.2.10-x64-portable.zip")),
        (Installation::Other, None),
    ] {
        assert_eq!(installation.file_name(version).as_deref(), name);
    }
    assert!(version > Version::parse("0.2.9").unwrap());
}
