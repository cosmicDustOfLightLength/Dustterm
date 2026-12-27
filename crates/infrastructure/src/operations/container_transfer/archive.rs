//! Streaming tar for copying container files, with limits when unpacking.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use dustterm_domain::files::TransferKind;
use tar::{Archive, Builder, EntryType, Header};

pub(crate) fn build_local_archive(
    source: &Path,
    kind: TransferKind,
    archive_name: &str,
    writer: impl Write,
    mut on_file_bytes: impl FnMut(u64),
) -> io::Result<()> {
    validate_archive_name(archive_name)?;
    let metadata = fs::symlink_metadata(source)?;
    match (
        kind,
        metadata.file_type().is_file(),
        metadata.file_type().is_dir(),
    ) {
        (TransferKind::File, true, _) | (TransferKind::Directory, _, true) => {}
        (_, false, false) => return Err(invalid_data("The transfer source type is not supported")),
        _ => return Err(invalid_data("The transfer source type does not match the request")),
    }

    let mut builder = Builder::new(writer);
    append_source_entry(&mut builder, source, archive_name, &mut on_file_bytes)?;
    builder.finish()
}

pub(crate) fn extract_local_archive_into_existing(
    reader: impl Read,
    staging_root: &Path,
    archive_name: &str,
    kind: TransferKind,
    mut on_file_bytes: impl FnMut(u64),
) -> io::Result<PathBuf> {
    validate_archive_name(archive_name)?;
    let staging_metadata = fs::symlink_metadata(staging_root)?;
    if staging_metadata.file_type().is_symlink() || !staging_metadata.is_dir() {
        return Err(invalid_data("The staging root must be the regular directory created this time"));
    }
    if fs::read_dir(staging_root)?.next().is_some() {
        return Err(invalid_data("The staging root must be empty"));
    }
    let object_root = staging_root.join(archive_name);
    let mut archive = Archive::new(reader);
    let entries = archive.entries()?;
    let mut root_prefix: Option<bool> = None;
    let mut seen = std::collections::HashSet::<PathBuf>::new();
    let mut file_entries = 0usize;

    for entry in entries {
        let mut entry = entry?;
        let archive_path = entry.path()?.into_owned();
        let components = safe_components(&archive_path)?;
        if components.is_empty() {
            return Err(invalid_data("The tar path is empty"));
        }
        let entry_type = entry.header().entry_type();
        let is_directory = entry_type.is_dir();
        let is_regular_file = entry_type.is_file() || entry_type == EntryType::Continuous;
        if !is_directory && !is_regular_file {
            return Err(invalid_data("The tar contains a link or special file that is not allowed"));
        }

        if root_prefix.is_none() {
            let starts_with_archive_root = components[0] == archive_name;
            root_prefix = Some(
                kind == TransferKind::Directory
                    && starts_with_archive_root
                    && (components.len() > 1 || is_directory),
            );
        }
        let relative_components = match (kind, root_prefix.unwrap_or(false)) {
            (TransferKind::Directory, true) => {
                if components[0] != archive_name {
                    return Err(invalid_data("The tar directory contains several top-level objects"));
                }
                &components[1..]
            }
            (TransferKind::Directory, false) => components.as_slice(),
            (TransferKind::File, _) => {
                if !is_regular_file || components.len() != 1 {
                    return Err(invalid_data("The tar file contains several or nested objects"));
                }
                file_entries += 1;
                if file_entries > 1 {
                    return Err(invalid_data("The tar file contains a duplicate object"));
                }
                &[]
            }
        };

        if kind == TransferKind::Directory && relative_components.is_empty() {
            if !is_directory {
                return Err(invalid_data("The tar directory root type is invalid"));
            }
            continue;
        }
        let relative = relative_components
            .iter()
            .fold(PathBuf::new(), |mut path, component| {
                path.push(component);
                path
            });
        if !seen.insert(relative.clone()) {
            return Err(invalid_data("The tar contains a duplicate path"));
        }
        let destination = if kind == TransferKind::File {
            object_root.clone()
        } else {
            object_root.join(&relative)
        };

        if is_directory {
            if kind == TransferKind::File {
                return Err(invalid_data("The tar file target cannot be a directory"));
            }
            ensure_safe_parent(staging_root, &destination)?;
            match fs::create_dir(&destination) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if !fs::symlink_metadata(&destination)?.file_type().is_dir() {
                        return Err(invalid_data("The tar path is taken by a non-directory"));
                    }
                }
                Err(error) => return Err(error),
            }
            set_safe_permissions(&destination, entry.header().mode().unwrap_or(0o755))?;
            continue;
        }

        if let Some(parent) = destination.parent() {
            create_safe_directories(staging_root, parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)?;
        let expected_size = entry.header().size()?;
        let copied = io::copy(
            &mut CountingReader::new(&mut entry, &mut on_file_bytes),
            &mut output,
        )?;
        if copied != expected_size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The tar file length does not match its header",
            ));
        }
        output.flush()?;
        set_safe_permissions(&destination, entry.header().mode().unwrap_or(0o644))?;
    }

    if kind == TransferKind::File && file_entries != 1 {
        return Err(invalid_data("The tar file lacks a single file object"));
    }
    if kind == TransferKind::Directory {
        create_safe_directories(staging_root, &object_root)?;
    }
    Ok(object_root)
}

fn append_source_entry<W: Write>(
    builder: &mut Builder<W>,
    source: &Path,
    archive_path: &str,
    on_file_bytes: &mut impl FnMut(u64),
) -> io::Result<()> {
    validate_archive_path(archive_path)?;
    let metadata = fs::symlink_metadata(source)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(invalid_data("Directory transfers do not follow or recreate symbolic links yet"));
    }
    if file_type.is_dir() {
        let mut header = tar_header(EntryType::Directory, 0, mode_for(&metadata));
        builder.append_data(&mut header, archive_path, io::empty())?;
        let mut children = fs::read_dir(source)?
            .map(|entry| entry.map(|entry| (entry.file_name(), entry.path())))
            .collect::<Result<Vec<_>, _>>()?;
        children.sort_by(|left, right| left.0.cmp(&right.0));
        for (name, child) in children {
            let name = name
                .to_str()
                .ok_or_else(|| invalid_data("The transfer path contains an entry that cannot be encoded"))?;
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
                return Err(invalid_data("The transfer path contains an invalid entry"));
            }
            let child_path = format!("{archive_path}/{name}");
            append_source_entry(builder, &child, &child_path, on_file_bytes)?;
        }
        return Ok(());
    }
    if !file_type.is_file() {
        return Err(invalid_data("Directory transfers do not support devices, pipes or sockets"));
    }

    let mut file = File::open(source)?;
    let opened_metadata = file.metadata()?;
    if !opened_metadata.is_file() || opened_metadata.len() != metadata.len() {
        return Err(invalid_data("A local file changed while it was being packed"));
    }
    let mut header = tar_header(
        EntryType::Regular,
        opened_metadata.len(),
        mode_for(&opened_metadata),
    );
    builder.append_data(
        &mut header,
        archive_path,
        &mut CountingReader::new(&mut file, on_file_bytes),
    )
}

struct CountingReader<'a, R, F> {
    inner: R,
    on_bytes: &'a mut F,
}

impl<'a, R, F> CountingReader<'a, R, F> {
    fn new(inner: R, on_bytes: &'a mut F) -> Self {
        Self { inner, on_bytes }
    }
}

impl<R, F> Read for CountingReader<'_, R, F>
where
    R: Read,
    F: FnMut(u64),
{
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        if count > 0 {
            (self.on_bytes)(count as u64);
        }
        Ok(count)
    }
}

fn tar_header(entry_type: EntryType, size: u64, mode: u32) -> Header {
    let mut header = Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_size(size);
    header.set_mode(mode & 0o777);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_cksum();
    header
}

fn validate_archive_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(invalid_data("The transfer object name is invalid"));
    }
    Ok(())
}

fn safe_components(path: &Path) -> io::Result<Vec<String>> {
    let mut components = Vec::new();
    for component in path.components() {
        let Component::Normal(value) = component else {
            return Err(invalid_data("The tar path must be a plain relative path"));
        };
        let value = value
            .to_str()
            .ok_or_else(|| invalid_data("The tar path contains an entry that cannot be encoded"))?;
        if value.is_empty()
            || value.contains(['/', '\\', ':'])
            || value.chars().any(char::is_control)
        {
            return Err(invalid_data("A tar path entry is invalid"));
        }
        components.push(value.to_owned());
    }
    Ok(components)
}

fn mode_for(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        if metadata.permissions().readonly() {
            0o444
        } else {
            0o644
        }
    }
}

fn create_safe_directories(root: &Path, target: &Path) -> io::Result<()> {
    let relative = target
        .strip_prefix(root)
        .map_err(|_| invalid_data("The staging path is out of bounds"))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(invalid_data("The staging directory path is invalid"));
        };
        current.push(name);
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let metadata = fs::symlink_metadata(&current)?;
                if !metadata.file_type().is_dir() {
                    return Err(invalid_data("The staging parent path is not a regular directory"));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn ensure_safe_parent(root: &Path, target: &Path) -> io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| invalid_data("The staging object has no parent directory"))?;
    create_safe_directories(root, parent)
}

fn set_safe_permissions(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

fn validate_archive_path(path: &str) -> io::Result<()> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', ':'])
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || path.chars().any(char::is_control)
    {
        return Err(invalid_data("The archive path is not a safe relative path"));
    }
    Ok(())
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
