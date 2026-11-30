// This experimental index stays in memory. Each lookup verifies coverage.
// A changed directory triggers a direct search and rebuild.
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use super::{SearchOutcome, SearchSource, SearchTraversal, WalkObservation, search_path};
use crate::item::{FsKind, SearchItem};
use crate::search_match::{RankKey, SearchMatcher};

const MAX_ROOTS: usize = 3;
const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: usize = 32 * 1024 * 1024;
static SNAPSHOTS: LazyLock<Mutex<HashMap<PathBuf, Arc<Snapshot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn enabled_for(root: &Path) -> bool {
    let Some(value) = std::env::var_os("COSMIC_FILES_SEARCH_INDEX_ROOTS") else {
        return false;
    };
    root.is_absolute()
        && std::env::split_paths(&value)
            .filter(|path| path.is_absolute())
            .take(MAX_ROOTS)
            .any(|path| path == root)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Stamp {
    device: u64,
    inode: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
    mode: u32,
}

impl From<Metadata> for Stamp {
    fn from(meta: Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
            mode: meta.mode(),
        }
    }
}

#[derive(Eq, PartialEq)]
struct DirectoryStamp {
    listing: Stamp,
    hidden: Option<Stamp>,
}

impl DirectoryStamp {
    fn read(path: &Path) -> Option<Self> {
        Some(Self {
            listing: fs::metadata(path).ok()?.into(),
            hidden: fs::symlink_metadata(path.join(".hidden"))
                .ok()
                .map(Into::into),
        })
    }
}

struct Snapshot {
    verified_at: Instant,
    paths: Vec<PathBuf>,
    directories: Vec<(PathBuf, DirectoryStamp)>,
    mount_boundaries: HashSet<PathBuf>,
}

impl Snapshot {
    fn still_valid(&self, root: &Path, running: &impl Fn() -> bool) -> bool {
        crate::storage::nested_mount_paths(root) == self.mount_boundaries
            && self.directories.iter().all(|(path, stamp)| {
                running()
                    && DirectoryStamp::read(path).as_ref() == Some(stamp)
                    && fs::read_dir(path).is_ok()
            })
    }
}

struct Capture {
    available: bool,
    bytes: usize,
    paths: Vec<PathBuf>,
    directories: Vec<(PathBuf, DirectoryStamp)>,
}

impl Capture {
    fn new() -> Self {
        Self {
            available: true,
            bytes: 0,
            paths: Vec::new(),
            directories: Vec::new(),
        }
    }

    fn record(&mut self, observation: WalkObservation<'_>) -> bool {
        let path = match observation {
            WalkObservation::Directory(path) | WalkObservation::Entry(path) => path,
        };
        self.bytes = self.bytes.saturating_add(path.as_os_str().len() + 128);
        if self.bytes > MAX_BYTES
            || (self.paths.len() >= MAX_ENTRIES && matches!(observation, WalkObservation::Entry(_)))
        {
            self.available = false;
            self.paths.clear();
            self.directories.clear();
            return false;
        }

        match observation {
            WalkObservation::Directory(path) => {
                let Some(stamp) = DirectoryStamp::read(path) else {
                    self.available = false;
                    return false;
                };
                self.directories.push((path.to_path_buf(), stamp));
            }
            WalkObservation::Entry(path) => self.paths.push(path.to_path_buf()),
        }
        true
    }
}

pub(super) fn search(
    root: &Path,
    matcher: &SearchMatcher,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
    source: &Cell<SearchSource>,
) -> SearchOutcome {
    let local = fs::metadata(root)
        .is_ok_and(|metadata| metadata.is_dir() && FsKind::new(&metadata) == FsKind::Local);
    if !local {
        source.set(SearchSource::IndexDegraded);
        return search_path(
            root,
            matcher,
            false,
            SearchTraversal::Recursive,
            running,
            hit,
            None,
        );
    }

    let old = SNAPSHOTS.lock().unwrap().get(root).cloned();
    if let Some(snapshot) = old {
        if snapshot.still_valid(root, running) {
            source.set(SearchSource::Indexed {
                entries: snapshot.paths.len(),
                age_seconds: snapshot.verified_at.elapsed().as_secs(),
            });
            return replay(&snapshot, matcher, running, hit);
        }
        SNAPSHOTS.lock().unwrap().remove(root);
        if !running() {
            return SearchOutcome::Stopped;
        }
    }

    source.set(SearchSource::DirectIndexRebuild);
    let started = Instant::now();
    let mut capture = Capture::new();
    let mount_boundaries = crate::storage::nested_mount_paths(root);
    let outcome = search_path(
        root,
        matcher,
        false,
        SearchTraversal::Recursive,
        running,
        hit,
        Some(&mut |observation| capture.record(observation)),
    );
    if outcome == SearchOutcome::Complete && capture.available && running() {
        let snapshot = Snapshot {
            verified_at: Instant::now(),
            paths: capture.paths,
            directories: capture.directories,
            mount_boundaries,
        };
        if snapshot.still_valid(root, running) {
            log::trace!(
                "search index rebuilt entries={} directories={} estimated_bytes={} elapsed={:?}",
                snapshot.paths.len(),
                snapshot.directories.len(),
                capture.bytes,
                started.elapsed()
            );
            let mut cache = SNAPSHOTS.lock().unwrap();
            if cache.len() < MAX_ROOTS || cache.contains_key(root) {
                cache.insert(root.to_path_buf(), Arc::new(snapshot));
                return outcome;
            }
        }
    }
    source.set(SearchSource::IndexDegraded);
    outcome
}

fn replay(
    snapshot: &Snapshot,
    matcher: &SearchMatcher,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    let mut outcome = SearchOutcome::Complete;
    for path in &snapshot.paths {
        if !running() {
            return SearchOutcome::Stopped;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let Some(quality) = matcher.match_name(name) else {
            continue;
        };
        let Ok(metadata) = fs::symlink_metadata(path) else {
            outcome = SearchOutcome::Partial;
            continue;
        };
        let rank = RankKey::new(path.clone(), quality, metadata.modified().ok());
        if !hit(
            rank,
            SearchItem::Path(path.clone(), name.to_string_lossy().into_owned(), metadata),
        ) {
            return SearchOutcome::Stopped;
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs::{File, FileTimes};
    use std::time::{Duration, SystemTime};

    fn query(
        root: &Path,
        text: &str,
    ) -> (SearchOutcome, SearchSource, BTreeMap<PathBuf, SystemTime>) {
        let source = Cell::new(SearchSource::Direct);
        let mut hits = BTreeMap::new();
        let outcome = search(
            root,
            &SearchMatcher::new(text),
            &|| true,
            &mut |_, item| {
                let SearchItem::Path(path, _, metadata) = item else {
                    panic!("path scope returned an unrelated item");
                };
                hits.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    metadata.modified().unwrap(),
                );
                true
            },
            &source,
        );
        (outcome, source.get(), hits)
    }

    #[test]
    fn reconciles_names_hidden_rules_and_fresh_metadata_before_replay() -> std::io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        if FsKind::new(&root.metadata()?) != FsKind::Local {
            return Ok(());
        }
        let directory = root.join("first");
        fs::create_dir(&directory)?;
        let file = File::create(directory.join("budget.ods"))?;
        let initial = SystemTime::UNIX_EPOCH + Duration::from_secs(50);
        file.set_times(FileTimes::new().set_modified(initial))?;
        let (outcome, source, initial_hits) = query(root, "budget");
        assert_eq!(outcome, SearchOutcome::Complete);
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert_eq!(
            initial_hits.get(Path::new("first/budget.ods")),
            Some(&initial)
        );

        let new_time = initial + Duration::from_secs(10);
        file.set_times(FileTimes::new().set_modified(new_time))?;
        let (_, source, refreshed_hits) = query(root, "budget");
        assert!(matches!(source, SearchSource::Indexed { .. }));
        assert_eq!(
            refreshed_hits.get(Path::new("first/budget.ods")),
            Some(&new_time)
        );

        fs::rename(&directory, root.join("renamed"))?;
        let manifest = root.join("renamed/.hidden");
        fs::write(&manifest, "")?;
        let (_, source, renamed_hits) = query(root, "budget");
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert_eq!(
            renamed_hits.keys().collect::<Vec<_>>(),
            [&PathBuf::from("renamed/budget.ods")]
        );

        fs::write(&manifest, "budget.ods\n")?;
        let (_, source, hidden_hits) = query(root, "budget");
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert!(hidden_hits.is_empty());

        fs::remove_file(root.join("renamed/budget.ods"))?;
        fs::create_dir(root.join("budget folder"))?;
        let (_, source, replaced_hits) = query(root, "budget");
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert_eq!(
            replaced_hits.keys().collect::<Vec<_>>(),
            [&PathBuf::from("budget folder")]
        );

        SNAPSHOTS.lock().unwrap().remove(root);
        Ok(())
    }

    #[test]
    fn inaccessible_directory_cannot_supply_cached_filenames() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let private = root.join("restricted");
        fs::create_dir(&private)?;
        fs::write(private.join("needle.txt"), "")?;
        let (_, _, initial) = query(root, "needle");
        assert_eq!(initial.len(), 1);

        let previous = private.metadata()?.permissions();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o111))?;
        let inaccessible = fs::read_dir(&private).is_err();
        let (outcome, source, hits) = query(root, "needle");
        fs::set_permissions(&private, previous)?;
        if inaccessible {
            assert_eq!(outcome, SearchOutcome::Partial);
            assert_eq!(source, SearchSource::IndexDegraded);
            assert!(hits.is_empty());
        }
        SNAPSHOTS.lock().unwrap().remove(root);
        Ok(())
    }

    #[test]
    fn cancels_before_using_a_snapshot_or_publishing_names() -> std::io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        fs::write(root.join("needle.txt"), "")?;
        let _ = query(root, "needle");
        let source = Cell::new(SearchSource::Direct);
        let outcome = search(
            root,
            &SearchMatcher::new("needle"),
            &|| false,
            &mut |_, _| panic!("a canceled run must not publish a result"),
            &source,
        );
        assert_eq!(outcome, SearchOutcome::Stopped);
        SNAPSHOTS.lock().unwrap().remove(root);
        Ok(())
    }
}
