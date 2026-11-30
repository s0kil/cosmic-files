use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SourceGuard {
    path: PathBuf,
    file_type: [bool; 3],
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl SourceGuard {
    pub(crate) fn new(path: PathBuf, metadata: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        Self {
            path,
            file_type: [metadata.is_dir(), metadata.is_file(), metadata.is_symlink()],
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(not(unix))]
            created: metadata.created().ok(),
        }
    }

    pub(crate) fn from_open_file(path: PathBuf, metadata: &compio::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        Self {
            path,
            file_type: [metadata.is_dir(), metadata.is_file(), metadata.is_symlink()],
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(not(unix))]
            created: metadata.created().ok(),
        }
    }

    pub(crate) fn is_directory(&self) -> bool {
        self.file_type[0]
    }

    pub(crate) fn at(&self, path: &Path) -> Self {
        let mut guard = self.clone();
        guard.path = path.to_path_buf();
        guard
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn matches_metadata(&self, metadata: &Metadata) -> bool {
        self == &Self::new(self.path.clone(), metadata)
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        let metadata = fs::symlink_metadata(&self.path)
            .map_err(|error| format!("{}: {}", self.path.display(), error))?;
        if self.matches_metadata(&metadata) {
            Ok(())
        } else {
            Err(format!(
                "{}: {}",
                self.path.display(),
                crate::fl!("operation-source-changed")
            ))
        }
    }
}

pub(crate) fn validate_transfer_paths(
    paths: Vec<PathBuf>,
    directory: &Path,
) -> Result<(Vec<PathBuf>, PathBuf), String> {
    let destination = fs::canonicalize(directory)
        .map_err(|error| format!("{}: {}", directory.display(), error))?;
    if !destination.is_dir() {
        return Err(format!(
            "{}: {}",
            destination.display(),
            io::ErrorKind::NotADirectory
        ));
    }
    let mut seen = HashSet::with_capacity(paths.len());
    let mut sources = Vec::with_capacity(paths.len());
    let mut selected_directories = HashSet::new();
    for path in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("{}: {}", path.display(), error))?;
        if metadata.is_dir() {
            let resolved = fs::canonicalize(&path)
                .map_err(|error| format!("{}: {}", path.display(), error))?;
            if destination.starts_with(&resolved) {
                return Err(crate::fl!(
                    "operation-destination-is-inside-source",
                    source = path.display().to_string(),
                    destination = destination.display().to_string()
                ));
            }
            selected_directories.insert(resolved);
        }
        sources.push(path);
    }
    if !selected_directories.is_empty() {
        sources.retain(|source| {
            let Some(parent) = source
                .parent()
                .and_then(|parent| fs::canonicalize(parent).ok())
            else {
                return true;
            };
            !parent
                .ancestors()
                .any(|ancestor| selected_directories.contains(ancestor))
        });
    }
    Ok((sources, destination))
}

pub(crate) fn same_directory(left: &Path, right: &Path) -> bool {
    fn with_current_directory(path: &Path) -> &Path {
        if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        }
    }

    let left = with_current_directory(left);
    let right = with_current_directory(right);
    if left == right {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if let (Ok(left), Ok(right)) = (fs::metadata(left), fs::metadata(right)) {
            return left.is_dir()
                && right.is_dir()
                && left.dev() == right.dev()
                && left.ino() == right.ino();
        }
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

// Compare the entries' containing directories and exact names. Looking at the
// leaf's inode would confuse distinct hard links and dereference symlink sources.
pub(crate) fn same_directory_entry(source: &Path, destination: &Path) -> bool {
    source
        .file_name()
        .zip(destination.file_name())
        .is_some_and(|(from, to)| {
            from == to
                && source
                    .parent()
                    .zip(destination.parent())
                    .is_some_and(|(from, to)| same_directory(from, to))
        })
}

pub(crate) fn rename_without_replacing(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};

        renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE).map_err(Into::into)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (source, destination);
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destructive_guard_rejects_a_replaced_file() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let original = directory.path().join("file");
        fs::write(&original, "old")?;
        let guard = SourceGuard::new(original.clone(), &fs::symlink_metadata(&original)?);
        assert!(guard.verify().is_ok());
        let previous = directory.path().join("previous");
        fs::rename(&original, &previous)?;
        fs::write(&original, "new")?;
        assert!(guard.verify().is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn equal_inodes_with_distinct_leaf_names_are_distinct_entries() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("original");
        let hard_link = fixture.path().join("hard-link");
        fs::write(&source, b"shared contents")?;
        fs::hard_link(&source, &hard_link)?;
        assert!(!same_directory_entry(&source, &hard_link));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn duplicate_destination_never_replaces_the_first_move() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        let target = directory.path().join("target");
        fs::write(&first, "first")?;
        fs::write(&second, "second")?;
        rename_without_replacing(&first, &target)?;
        let duplicate = rename_without_replacing(&second, &target).unwrap_err();
        assert_eq!(duplicate.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&target)?, "first");
        assert_eq!(fs::read_to_string(&second)?, "second");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn transfer_rejects_a_destination_symlink_below_a_source_directory() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir()?;
        let source = directory.path().join("source");
        let subdirectory = source.join("child");
        fs::create_dir_all(&subdirectory)?;
        let destination = directory.path().join("alias");
        symlink(&subdirectory, &destination)?;
        assert!(validate_transfer_paths(vec![source.clone()], &destination).is_err());

        let other = directory.path().join("other");
        fs::create_dir(&other)?;
        let (sources, _) = validate_transfer_paths(vec![source.clone(), source.clone()], &other)
            .map_err(io::Error::other)?;
        assert_eq!(sources, vec![source]);
        Ok(())
    }
}
