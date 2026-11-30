// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use cosmic::cosmic_config::{self, ConfigGet, ConfigSet};
use cosmic::iced::futures::{SinkExt, StreamExt, channel::mpsc};
use cosmic::iced::{Subscription, stream};
use serde::{Deserialize, Serialize};

use crate::location::{Location, SearchLocation};
use crate::tab::{SearchFilter, SearchOrder, SearchTraversal};

const CONFIG_ID: &str = "com.system76.CosmicFiles.SavedSearches";
const VERSION: u64 = 1;
const KEY_PREFIX: &str = "search-";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct SavedSearchId(u64);

impl SavedSearchId {
    fn key(self) -> String {
        format!("{KEY_PREFIX}{:016x}", self.0)
    }

    fn from_key(key: &str) -> Option<Self> {
        let id = key.strip_prefix(KEY_PREFIX)?;
        let id = u64::from_str_radix(id, 16).ok().map(Self)?;
        (id.key() == key).then_some(id)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct SearchPreferences {
    pub order: SearchOrder,
    pub filter: SearchFilter,
    pub traversal: SearchTraversal,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SavedSearchRoot {
    // OsString's Unix representation preserves non-UTF-8 directory names.
    path: OsString,
    device: u64,
    inode: u64,
}

impl SavedSearchRoot {
    #[cfg(unix)]
    fn unsupported_mount_namespace(path: &Path) -> bool {
        if path.starts_with("/media") || path.starts_with("/run/media") || path.starts_with("/mnt")
        {
            return true;
        }
        path.strip_prefix("/run/user").is_ok_and(|relative| {
            relative
                .components()
                .nth(1)
                .is_some_and(|part| part.as_os_str() == "gvfs")
        })
    }

    #[cfg(unix)]
    pub(crate) fn capture(path: &Path) -> io::Result<Self> {
        let metadata = persistent_path_metadata(path)?;
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Self::from_metadata(path, &metadata).ok_or_else(|| io::ErrorKind::Unsupported.into())
    }

    #[cfg(unix)]
    pub(crate) fn from_metadata(path: &Path, metadata: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;

        if !path.is_absolute()
            || Self::unsupported_mount_namespace(path)
            || !metadata.is_dir()
            || crate::item::FsKind::new(metadata) != crate::item::FsKind::Local
        {
            return None;
        }
        Some(Self {
            path: path.components().collect::<PathBuf>().into_os_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    #[cfg(not(unix))]
    pub(crate) fn from_metadata(_path: &Path, _metadata: &std::fs::Metadata) -> Option<Self> {
        None
    }

    #[cfg(not(unix))]
    pub(crate) fn capture(_path: &Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(crate) fn path(&self) -> &Path {
        Path::new(&self.path)
    }

    pub(crate) fn revalidate(&self) -> io::Result<PathBuf> {
        let current = Self::capture(self.path())?;
        if self != &current {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(PathBuf::from(current.path))
    }
}

fn persistent_path_metadata(path: &Path) -> io::Result<Metadata> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    if SavedSearchRoot::unsupported_mount_namespace(path) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    crate::storage::check_persistent_mounts(path)?;
    let mut checked = PathBuf::new();
    let mut metadata = None;
    for component in path.components() {
        if metadata
            .as_ref()
            .is_some_and(|previous: &Metadata| !previous.is_dir())
        {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        checked.push(component.as_os_str());
        let info = fs::symlink_metadata(&checked)?;
        if info.is_symlink() {
            return Err(io::ErrorKind::NotFound.into());
        }
        metadata = Some(info);
    }
    metadata.ok_or_else(|| io::ErrorKind::NotFound.into())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FilePinIdentity {
    device: u64,
    inode: u64,
    // Birth time distinguishes a new file that happens to reuse the inode.
    created: SystemTime,
}

impl FilePinIdentity {
    #[cfg(unix)]
    pub(crate) fn observe(path: &Path, metadata: &Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;

        if !path.is_absolute()
            || SavedSearchRoot::unsupported_mount_namespace(path)
            || !metadata.is_file()
            || crate::item::FsKind::new(metadata) != crate::item::FsKind::Local
        {
            return None;
        }
        let created = metadata.created().ok()?;
        created.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            created,
        })
    }

    #[cfg(not(unix))]
    pub(crate) fn observe(_path: &Path, _metadata: &Metadata) -> Option<Self> {
        None
    }

    pub(crate) fn capture(path: &Path) -> io::Result<Option<Self>> {
        let metadata = persistent_path_metadata(path)?;
        if !metadata.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self::observe(path, &metadata))
    }

    pub(crate) fn revalidate(&self, path: &Path) -> io::Result<()> {
        match Self::capture(path)? {
            Some(current) if self == &current => Ok(()),
            _ => Err(io::ErrorKind::NotFound.into()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SavedSearch {
    version: u64,
    pub id: SavedSearchId,
    pub label: String,
    pub(crate) root: SavedSearchRoot,
    pub query: String,
    pub show_hidden: bool,
    #[serde(default)]
    pub(crate) preferences: SearchPreferences,
}

impl SavedSearch {
    pub(crate) fn capture(
        label: String,
        path: &Path,
        query: String,
        show_hidden: bool,
        preferences: SearchPreferences,
    ) -> io::Result<Self> {
        let search = Self {
            version: VERSION,
            id: SavedSearchId(fastrand::u64(..)),
            label: label.trim().to_owned(),
            root: SavedSearchRoot::capture(path)?,
            query,
            show_hidden,
            preferences,
        };
        if !search.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(search)
    }

    fn valid(&self) -> bool {
        self.version == VERSION
            && !self.label.trim().is_empty()
            && !self.query.trim().is_empty()
            && self.root.path().is_absolute()
    }

    pub(crate) fn location(&self) -> io::Result<Location> {
        Ok(Location::Search(
            SearchLocation::Path(self.root.revalidate()?),
            self.query.clone(),
            self.show_hidden,
            Instant::now(),
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SavedSearchEntry {
    Ready(SavedSearch),
    Unreadable(SavedSearchId),
}

impl SavedSearchEntry {
    pub(crate) fn id(&self) -> SavedSearchId {
        match self {
            Self::Ready(search) => search.id,
            Self::Unreadable(id) => *id,
        }
    }

    pub(crate) fn sidebar_label(&self, entries: &[Self]) -> String {
        let Self::Ready(search) = self else {
            return crate::fl!("saved-search-unreadable");
        };
        let mut peers = entries
            .iter()
            .filter_map(|entry| match entry {
                Self::Ready(peer) if peer.id != search.id && peer.label == search.label => {
                    Some(peer)
                }
                _ => None,
            })
            .peekable();
        if peers.peek().is_none() {
            return search.label.clone();
        }
        let label = format!(
            "{} — {} · {}",
            search.label,
            search.query,
            search.root.path().display()
        );
        let mut collisions = peers
            .filter(|peer| {
                peer.query == search.query
                    && peer.root.path().to_string_lossy() == search.root.path().to_string_lossy()
            })
            .peekable();
        if collisions.peek().is_some() {
            let number = 1 + collisions.filter(|peer| peer.id.0 < search.id.0).count();
            crate::fl!(
                "saved-search-collision-label",
                number = number,
                label = label
            )
        } else {
            label
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SavedSearchStore(cosmic_config::Config);

impl SavedSearchStore {
    pub(crate) fn new() -> Result<Self, cosmic_config::Error> {
        cosmic_config::Config::new(CONFIG_ID, VERSION).map(Self)
    }

    pub(crate) fn load(&self) -> Result<Vec<SavedSearchEntry>, cosmic_config::Error> {
        let directory = self
            .0
            .user_path()
            .ok_or(cosmic_config::Error::NoConfigDirectory)?;
        let mut entries = Vec::new();
        for entry in directory.read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(SavedSearchId::from_key) else {
                continue;
            };
            entries.push(match self.get(id) {
                Ok(search) => SavedSearchEntry::Ready(search),
                Err(cosmic_config::Error::NotFound) if !entry.path().exists() => continue,
                Err(_) => SavedSearchEntry::Unreadable(id),
            });
        }
        entries.sort_by(|first, second| match (first, second) {
            (SavedSearchEntry::Ready(a), SavedSearchEntry::Ready(b)) => {
                crate::localize::LANGUAGE_SORTER
                    .compare(&a.label, &b.label)
                    .then_with(|| a.id.cmp(&b.id))
            }
            (SavedSearchEntry::Ready(_), SavedSearchEntry::Unreadable(_)) => {
                std::cmp::Ordering::Less
            }
            (SavedSearchEntry::Unreadable(_), SavedSearchEntry::Ready(_)) => {
                std::cmp::Ordering::Greater
            }
            (SavedSearchEntry::Unreadable(a), SavedSearchEntry::Unreadable(b)) => a.cmp(b),
        });
        Ok(entries)
    }

    pub(crate) fn get(&self, id: SavedSearchId) -> Result<SavedSearch, cosmic_config::Error> {
        let search: SavedSearch = self.0.get_local(&id.key())?;
        if search.id != id || !search.valid() {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        Ok(search)
    }

    pub(crate) fn save(&self, search: &SavedSearch) -> Result<(), cosmic_config::Error> {
        self.write(search, None)
    }

    pub(crate) fn edit(
        &self,
        search: &SavedSearch,
        expected: &SavedSearch,
    ) -> Result<(), cosmic_config::Error> {
        self.write(search, Some(expected))
    }

    fn write(
        &self,
        search: &SavedSearch,
        expected: Option<&SavedSearch>,
    ) -> Result<(), cosmic_config::Error> {
        if !search.valid() {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        let _lock = self.lock()?;
        match (expected, self.get(search.id)) {
            (None, Err(cosmic_config::Error::NotFound)) => {}
            (Some(expected), Ok(actual)) if expected == &actual => {}
            (_, Err(error)) => return Err(error),
            _ => return Err(io::Error::from(io::ErrorKind::AlreadyExists).into()),
        }
        self.0.set(&search.id.key(), search)
    }

    fn lock(&self) -> Result<std::fs::File, cosmic_config::Error> {
        let directory = self
            .0
            .user_path()
            .ok_or(cosmic_config::Error::NoConfigDirectory)?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(".write-lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub(crate) fn remove(&self, id: SavedSearchId) -> Result<(), cosmic_config::Error> {
        let _lock = self.lock()?;
        let path = self
            .0
            .user_path()
            .ok_or(cosmic_config::Error::NoConfigDirectory)?
            .join(id.key());
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn config(&self) -> &cosmic_config::Config {
        &self.0
    }

    pub(crate) fn subscription() -> Subscription<Vec<SavedSearchEntry>> {
        struct SavedSearchWatch;
        Subscription::run_with(std::any::TypeId::of::<SavedSearchWatch>(), |_| {
            stream::channel(
                4,
                |mut output: mpsc::Sender<Vec<SavedSearchEntry>>| async move {
                    let Ok(store) = Self::new() else {
                        return;
                    };
                    let (tx, mut rx) = mpsc::channel(1);
                    let watcher = store.config().watch(move |_, keys| {
                        if keys
                            .iter()
                            .any(|key| SavedSearchId::from_key(key).is_some())
                        {
                            let _ = tx.clone().try_send(());
                        }
                    });
                    loop {
                        let load = store.clone();
                        if let Ok(Ok(searches)) =
                            tokio::task::spawn_blocking(move || load.load()).await
                            && output.send(searches).await.is_err()
                        {
                            break;
                        }
                        if watcher.is_err() || rx.next().await.is_none() {
                            break;
                        }
                    }
                },
            )
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;
    use crate::config::{CONFIG_VERSION, Favorite};

    #[test]
    fn equal_saved_search_names_and_queries_have_distinct_sidebar_labels() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let mut first = SavedSearch::capture(
            "Budget".into(),
            fixture.path(),
            "filing".into(),
            false,
            SearchPreferences::default(),
        )?;
        first.id = SavedSearchId(1);
        let mut second = first.clone();
        second.id = SavedSearchId(2);
        second.preferences.traversal = SearchTraversal::CurrentFolder;
        let entries = [
            SavedSearchEntry::Ready(first),
            SavedSearchEntry::Ready(second),
        ];
        let first_label = entries[0].sidebar_label(&entries);
        let second_label = entries[1].sidebar_label(&entries);
        assert_ne!(first_label, second_label);
        assert!(
            first_label
                .replace(['\u{2068}', '\u{2069}'], "")
                .starts_with("1. Budget — filing")
        );
        assert!(
            second_label
                .replace(['\u{2068}', '\u{2069}'], "")
                .starts_with("2. Budget — filing")
        );
        Ok(())
    }

    #[test]
    fn saved_searches_preserve_favorites_and_load_valid_records_independently() -> anyhow::Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let config_path = fixture.path().to_path_buf();
        let config = cosmic_config::Config::with_custom_path(
            "com.system76.CosmicFiles",
            CONFIG_VERSION,
            config_path.clone(),
        )?;
        let favorites = vec![Favorite::Home, Favorite::Path(config_path.clone())];
        config.set("favorites", &favorites)?;
        let store = SavedSearchStore(cosmic_config::Config::with_custom_path(
            CONFIG_ID,
            VERSION,
            config_path,
        )?);
        assert!(store.load()?.is_empty());

        let search = SavedSearch::capture(
            "Work".into(),
            fixture.path(),
            "meeting notes".into(),
            true,
            SearchPreferences {
                order: SearchOrder::Modified,
                traversal: SearchTraversal::CurrentFolder,
                ..SearchPreferences::default()
            },
        )?;
        let (changed, events) = std::sync::mpsc::sync_channel(4);
        let key = search.id.key();
        let _watcher = store.config().watch(move |_, keys| {
            if keys.contains(&key) {
                let _ = changed.try_send(());
            }
        })?;
        store.save(&search)?;
        events.recv_timeout(std::time::Duration::from_secs(5))?;
        let bad_id = SavedSearchId(search.id.0.wrapping_add(1));
        store.config().set(&bad_id.key(), "invalid record")?;
        assert_eq!(
            store.load()?,
            [
                SavedSearchEntry::Ready(search.clone()),
                SavedSearchEntry::Unreadable(bad_id)
            ]
        );
        store.remove(bad_id)?;
        assert_eq!(store.get(search.id)?, search);
        let mut edited = search.clone();
        edited.label = "Updated".into();
        store.edit(&edited, &search)?;
        assert!(store.edit(&search, &search).is_err());
        store.remove(search.id)?;
        assert!(store.edit(&edited, &edited).is_err());
        assert_eq!(config.get_local::<Vec<Favorite>>("favorites")?, favorites);
        Ok(())
    }

    #[test]
    fn saved_search_root_retains_raw_names_and_rejects_a_replacement() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture
            .path()
            .join(OsString::from_vec(b"synthetic-\xff".to_vec()));
        std::fs::create_dir(&root)?;
        let search = SavedSearch::capture(
            "Fixture".into(),
            &root,
            "item".into(),
            false,
            SearchPreferences::default(),
        )?;
        let store = SavedSearchStore(cosmic_config::Config::with_custom_path(
            CONFIG_ID,
            VERSION,
            fixture.path().to_path_buf(),
        )?);
        store.save(&search)?;
        let loaded = store.get(search.id)?;
        let Location::Search(SearchLocation::Path(path), query, hidden, _) = loaded.location()?
        else {
            unreachable!("local search fixture")
        };
        assert_eq!(path, root);
        assert_eq!(query, "item");
        assert!(!hidden);

        std::fs::rename(&root, fixture.path().join("former-root"))?;
        std::os::unix::fs::symlink(fixture.path().join("former-root"), &root)?;
        assert_eq!(
            loaded.location().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::remove_file(&root)?;
        std::fs::create_dir(&root)?;
        assert_eq!(
            loaded.location().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(store.get(search.id)?, loaded);
        store.remove(search.id)?;
        assert!(root.is_dir());
        assert!(store.load()?.is_empty());
        Ok(())
    }
}
