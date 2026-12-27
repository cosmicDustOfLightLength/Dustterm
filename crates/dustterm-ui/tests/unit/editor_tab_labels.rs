
use std::path::PathBuf;

use dustterm_domain::{files::FileEndpoint, identity::HostId};

use super::{
    disambiguated_tab_titles_with_names, editor_visible_context_label, endpoint_target_label,
};
use crate::features::files::FileTargetNameState;

fn remote(host: &str, path: &str) -> FileEndpoint {
    FileEndpoint::remote(HostId::parse(host).expect("host id is valid"), path)
        .expect("remote path is valid")
}

fn titles(endpoints: &[FileEndpoint]) -> Vec<String> {
    let input = endpoints
        .iter()
        .map(|endpoint| (endpoint, "same.txt"))
        .collect::<Vec<_>>();
    disambiguated_tab_titles_with_names(&input, &FileTargetNameState::default())
}

#[test]
fn unique_basename_stays_concise() {
    let endpoints = [
        FileEndpoint::Local {
            path: PathBuf::from("workspace/README.md"),
        },
        FileEndpoint::Local {
            path: PathBuf::from("workspace/notes.txt"),
        },
    ];
    let input = endpoints
        .iter()
        .map(|endpoint| {
            (
                endpoint,
                match endpoint {
                    FileEndpoint::Local { path } => path.file_name().unwrap().to_str().unwrap(),
                    _ => unreachable!(),
                },
            )
        })
        .collect::<Vec<_>>();

    assert_eq!(
        disambiguated_tab_titles_with_names(&input, &FileTargetNameState::default()),
        ["README.md", "notes.txt"]
    );
}

#[test]
fn same_basename_uses_distinct_parent_paths() {
    let endpoints = [
        remote("host-a", "/srv/project/b/same.txt"),
        remote("host-a", "/srv/project/a/same.txt"),
    ];

    assert_eq!(titles(&endpoints), ["b/same.txt", "a/same.txt"]);
}

#[test]
fn duplicate_parent_names_climb_until_paths_differ() {
    let endpoints = [
        remote("host-a", "/srv/one/a/same.txt"),
        remote("host-a", "/srv/two/a/same.txt"),
    ];

    assert_eq!(titles(&endpoints), ["one/a/same.txt", "two/a/same.txt"]);
}

#[test]
fn identical_remote_paths_include_host_identity() {
    let endpoints = [
        remote("host-a", "/srv/shared/same.txt"),
        remote("host-b", "/srv/shared/same.txt"),
    ];
    let labels = titles(&endpoints);

    assert!(labels[0].contains("host-a"));
    assert!(labels[1].contains("host-b"));
    assert!(!labels[0].contains("host-b"));
    assert!(!labels[1].contains("host-a"));
    assert_ne!(labels[0], labels[1]);
}

#[test]
fn target_accessibility_label_contains_host_and_full_path() {
    let endpoint = remote("prod-west", "/srv/project/a/same.txt");
    let label = endpoint_target_label(&endpoint, &FileTargetNameState::default());

    assert!(label.contains("prod-west"));
    assert!(label.contains("/srv/project/a/same.txt"));
}

#[test]
fn remote_editor_context_keeps_saved_name_and_shows_basename() {
    let endpoint = remote("prod-west", "/srv/project/a/same.txt");
    let label = editor_visible_context_label(&endpoint, "SSH · SSH · r41(isolated)");

    assert_eq!(label, "SSH · r41(isolated) · same.txt");
    assert!(!label.contains("/srv/project/a"));
    assert!(!label.contains("prod-west"));

    let root_file = remote("prod-west", "/same.txt");
    assert_eq!(
        editor_visible_context_label(&root_file, "SSH · SSH · r41(isolated)"),
        "SSH · r41(isolated) · same.txt"
    );
}

#[cfg(windows)]
#[test]
fn windows_paths_keep_their_drive_when_required() {
    let endpoints = [
        FileEndpoint::Local {
            path: PathBuf::from(r"C:\work\same.txt"),
        },
        FileEndpoint::Local {
            path: PathBuf::from(r"D:\work\same.txt"),
        },
    ];
    let labels = titles(&endpoints);

    assert!(labels[0].contains(r"C:\work\same.txt"));
    assert!(labels[1].contains(r"D:\work\same.txt"));
}
