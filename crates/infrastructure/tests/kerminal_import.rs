//! The first start copies the Kerminal data folder and leaves the original alone.

use std::{fs, path::PathBuf};

use dustterm_infrastructure::{kerminal_import::import_once, storage::StorageCoordinator};
use rusqlite::Connection;

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("dustterm-import-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn copies_settings_passwords_and_history_once() {
    let home = Home::new("copy");
    let (old, new) = (home.0.join(".kerminal"), home.0.join(".dustterm"));
    home.write(".kerminal/settings.toml", "a = 1");
    home.write(".kerminal/hosts/server.toml", "b = 2");
    home.write(".kerminal/secrets/vault.toml", "secret");
    for skipped in ["logs/x.log", "plugins/x/plugin.toml", "sync/x", "kerminal-config.md"] {
        home.write(&format!(".kerminal/{skipped}"), "x");
    }
    fs::create_dir_all(old.join("data")).unwrap();
    // The open connection keeps the entry in the write-ahead log.
    let history = Connection::open(old.join("data/command.sqlite")).unwrap();
    history
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(v); INSERT INTO t VALUES (7);")
        .unwrap();

    let sources = [home.0.join(".missing"), old.clone()];
    assert_eq!(import_once(&sources, &new).unwrap(), Some(old.clone()));

    assert_eq!(fs::read_to_string(new.join("settings.toml")).unwrap(), "a = 1");
    assert_eq!(fs::read_to_string(new.join("hosts/server.toml")).unwrap(), "b = 2");
    for skipped in ["logs", "plugins", "sync", "kerminal-config.md", "data/command.sqlite-wal"] {
        assert!(!new.join(skipped).exists(), "{skipped} must not be copied");
    }
    let value: i64 = Connection::open(new.join("data/command.sqlite"))
        .unwrap()
        .query_row("SELECT v FROM t", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, 7);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(new.join("secrets/vault.toml")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(old.join("plugins/x/plugin.toml").exists());

    fs::write(old.join("settings.toml"), "a = 9").unwrap();
    assert_eq!(import_once(&sources, &new).unwrap(), None);
    assert_eq!(fs::read_to_string(new.join("settings.toml")).unwrap(), "a = 1");
}

#[test]
fn starts_empty_without_old_data() {
    let home = Home::new("empty");
    fs::create_dir_all(home.0.join(".kerminal/logs")).unwrap();
    let new = home.0.join(".dustterm");
    assert_eq!(import_once(&[home.0.join(".kerminal")], &new).unwrap(), None);
    assert!(!new.exists());
}

#[test]
fn busy_old_folder_leaves_nothing_behind() {
    let home = Home::new("busy");
    home.write(".kerminal/settings.toml", "a = 1");
    let (old, new) = (home.0.join(".kerminal"), home.0.join(".dustterm"));
    let storage = StorageCoordinator::new(old.clone());
    let guard = storage.lock().unwrap();
    assert!(import_once(std::slice::from_ref(&old), &new).is_err());
    drop(guard);
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
    assert!(import_once(std::slice::from_ref(&old), &new).unwrap().is_some());
}
