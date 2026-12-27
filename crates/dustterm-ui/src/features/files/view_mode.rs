//! How files are shown; the operations stay the same.

use dustterm_domain::files::FileEntryKind;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FilesViewMode {
    #[default]
    List,
    Tree,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum FileEntryFilter {
    #[default]
    All,
    Files,
    Directories,
}

impl FileEntryFilter {
    pub(super) fn matches(self, kind: FileEntryKind) -> bool {
        match self {
            Self::All => true,
            Self::Files => kind == FileEntryKind::File,
            Self::Directories => kind == FileEntryKind::Directory,
        }
    }
}
