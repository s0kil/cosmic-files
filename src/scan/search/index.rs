// This experimental index stays in memory. Each lookup verifies coverage.
// A changed directory triggers a direct search and rebuild.
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use super::{
    PathSearch, SearchOutcome, SearchProgress, SearchSource, SearchTraversal, WalkObservation,
    search_path,
};
use crate::item::SearchItem;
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
    fn read(path: &Path, running: &impl Fn() -> bool) -> Option<Self> {
        if !running() {
            return None;
        }
        let listing = fs::symlink_metadata(path).ok()?;
        if !listing.is_dir() || !running() {
            return None;
        }
        Some(Self {
            listing: listing.into(),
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
    excluded_mounts: usize,
}

impl Snapshot {
    fn still_valid(
        &self,
        root: &Path,
        mount_boundaries: &HashSet<PathBuf>,
        running: &impl Fn() -> bool,
    ) -> bool {
        if *mount_boundaries != self.mount_boundaries || !self.paths_in_scope(root, running) {
            return false;
        }
        self.directories.iter().all(|(path, stamp)| {
            DirectoryStamp::read(path, running).as_ref() == Some(stamp)
                && running()
                && fs::read_dir(path).is_ok()
        }) && running()
    }

    fn paths_in_scope(&self, root: &Path, running: &impl Fn() -> bool) -> bool {
        let mut verified_parents = HashSet::with_capacity(self.directories.len());
        for (path, _) in &self.directories {
            // Direct traversal records the root first and visits parents before children.
            if !running()
                || (path != root
                    && (!path
                        .parent()
                        .is_some_and(|parent| verified_parents.contains(parent))
                        || path.file_name().is_none()))
                || self.mount_boundaries.contains(path)
                || !verified_parents.insert(path.as_path())
            {
                return false;
            }
        }
        verified_parents.contains(root)
            && self.paths.iter().all(|path| {
                running()
                    && path != root
                    && path.file_name().is_some()
                    && path
                        .parent()
                        .is_some_and(|parent| verified_parents.contains(parent))
                    && !self.mount_boundaries.contains(path)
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

    fn record(&mut self, observation: WalkObservation<'_>, running: &impl Fn() -> bool) -> bool {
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
                let Some(stamp) = DirectoryStamp::read(path, running) else {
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

fn eligible_root(root: &Path, running: &impl Fn() -> bool) -> Option<(PathBuf, Metadata)> {
    use crate::storage::check_persistent_mounts;

    if !running()
        || !root.is_absolute()
        || root.components().any(|part| part == Component::ParentDir)
        || check_persistent_mounts(root).is_err()
    {
        return None;
    }

    // Do not follow an alias during index admission. The direct scanner can
    // still handle it as an explicitly selected search root.
    let mut prefix = PathBuf::new();
    for part in root.components() {
        prefix.push(part);
        if !running()
            || !prefix
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir())
        {
            return None;
        }
    }
    if !running() {
        return None;
    }
    let resolved = root.canonicalize().ok()?;
    if !running() || check_persistent_mounts(&resolved).is_err() || !running() {
        return None;
    }
    let metadata = fs::symlink_metadata(&resolved).ok()?;
    metadata.is_dir().then_some((resolved, metadata))
}

pub(super) fn search(
    root: &Path,
    matcher: &SearchMatcher,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
    progress: &SearchProgress,
) -> SearchOutcome {
    let resolved = eligible_root(root, running);
    if !running() {
        return SearchOutcome::Stopped;
    }
    let Some((resolved, metadata)) = resolved else {
        SNAPSHOTS.lock().unwrap().remove(root);
        progress.source.set(SearchSource::IndexDegraded);
        return search_path(
            &PathSearch::new(root, false, SearchTraversal::Recursive, running),
            matcher,
            progress,
            running,
            hit,
            None,
        );
    };

    let observed = progress.observe_directory(&resolved, &metadata);
    if !running() {
        return SearchOutcome::Stopped;
    }
    if let Err(outcome) = observed {
        SNAPSHOTS.lock().unwrap().remove(root);
        return outcome;
    }

    let search = PathSearch {
        root,
        show_hidden: false,
        traversal: SearchTraversal::Recursive,
        mount_paths: crate::storage::nested_mount_paths(root, &resolved),
    };

    let old = SNAPSHOTS.lock().unwrap().get(root).cloned();
    if let Some(snapshot) = old {
        if snapshot.still_valid(root, &search.mount_paths, running) {
            progress.source.set(SearchSource::Indexed {
                entries: snapshot.paths.len(),
                age_seconds: snapshot.verified_at.elapsed().as_secs(),
            });
            progress.excluded_mounts.set(snapshot.excluded_mounts);
            return replay(&snapshot, matcher, running, hit);
        }
        if !running() {
            return SearchOutcome::Stopped;
        }
        let mut cache = SNAPSHOTS.lock().unwrap();
        if cache
            .get(root)
            .is_some_and(|old| Arc::ptr_eq(old, &snapshot))
        {
            cache.remove(root);
        }
    }

    progress.source.set(SearchSource::DirectIndexRebuild);
    let started = Instant::now();
    let mut capture = Capture::new();
    let outcome = search_path(
        &search,
        matcher,
        progress,
        running,
        hit,
        Some(&mut |observation| capture.record(observation, running)),
    );
    if outcome == SearchOutcome::Complete
        && capture.available
        && eligible_root(root, running).is_some_and(|(path, _)| path == resolved)
        && running()
    {
        let snapshot = Snapshot {
            verified_at: Instant::now(),
            paths: capture.paths,
            directories: capture.directories,
            mount_boundaries: search.mount_paths,
            excluded_mounts: progress.excluded_mounts.get(),
        };
        let current_mounts = crate::storage::nested_mount_paths(root, &resolved);
        if snapshot.still_valid(root, &current_mounts, running) {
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
    progress.source.set(SearchSource::IndexDegraded);
    if running() {
        outcome
    } else {
        SearchOutcome::Stopped
    }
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
        let metadata = fs::symlink_metadata(path);
        if !running() {
            return SearchOutcome::Stopped;
        }
        let Ok(metadata) = metadata else {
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

    static SNAPSHOT_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn query(
        root: &Path,
        text: &str,
    ) -> (SearchOutcome, SearchSource, BTreeMap<PathBuf, SystemTime>) {
        let progress = SearchProgress::default();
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
            &progress,
        );
        (outcome, progress.source.get(), hits)
    }

    #[test]
    fn reconciles_names_hidden_rules_and_fresh_metadata_before_replay() -> std::io::Result<()> {
        let _test = SNAPSHOT_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        if eligible_root(root, &|| true).is_none() {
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

        let _test = SNAPSHOT_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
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
        let _test = SNAPSHOT_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        fs::write(root.join("needle.txt"), "")?;
        let _ = query(root, "needle");
        let progress = SearchProgress::default();
        let outcome = search(
            root,
            &SearchMatcher::new("needle"),
            &|| false,
            &mut |_, _| panic!("a canceled run must not publish a result"),
            &progress,
        );
        assert_eq!(outcome, SearchOutcome::Stopped);
        SNAPSHOTS.lock().unwrap().remove(root);
        Ok(())
    }

    #[test]
    fn rejects_unsafe_mounts_and_symlink_ancestors() -> std::io::Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let alias = fixture.path().join("alias");
        symlink("/proc/self", &alias)?;
        assert!(eligible_root(Path::new("/proc/self/fd"), &|| true).is_none());
        assert!(eligible_root(&alias.join("fd"), &|| true).is_none());
        Ok(())
    }

    #[test]
    fn a_root_replaced_by_an_alias_discards_its_cache_and_searches_directly() -> std::io::Result<()>
    {
        use std::os::unix::fs::symlink;

        let _test = SNAPSHOT_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("root");
        let target = fixture.path().join("target");
        fs::create_dir(&root)?;
        if eligible_root(&root, &|| true).is_none() {
            return Ok(());
        }
        fs::create_dir(&target)?;
        fs::write(root.join("needle-old"), "")?;
        fs::write(target.join("needle-direct"), "")?;
        let (_, source, _) = query(&root, "needle");
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert!(SNAPSHOTS.lock().unwrap().contains_key(&root));

        fs::rename(&root, fixture.path().join("old-root"))?;
        symlink(&target, &root)?;
        let (outcome, source, hits) = query(&root, "needle");
        assert_eq!(outcome, SearchOutcome::Complete);
        assert_eq!(source, SearchSource::IndexDegraded);
        assert_eq!(
            hits.into_keys().collect::<Vec<_>>(),
            [PathBuf::from("needle-direct")]
        );
        assert!(!SNAPSHOTS.lock().unwrap().contains_key(&root));
        Ok(())
    }

    #[test]
    fn out_of_scope_snapshot_paths_are_discarded_before_replay() -> std::io::Result<()> {
        let _test = SNAPSHOT_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("selected");
        let excluded = fixture.path().join("needle-excluded");
        fs::create_dir(&root)?;
        if eligible_root(&root, &|| true).is_none() {
            return Ok(());
        }
        fs::write(root.join("needle-local"), "")?;
        fs::write(&excluded, "")?;
        assert_eq!(query(&root, "needle").1, SearchSource::DirectIndexRebuild);
        {
            let mut cache = SNAPSHOTS.lock().unwrap();
            let snapshot = Arc::get_mut(cache.get_mut(&root).unwrap()).unwrap();
            snapshot.paths.push(excluded);
            snapshot.paths.push(root.join("../needle-excluded"));
        }
        let (outcome, source, hits) = query(&root, "needle");
        assert_eq!(outcome, SearchOutcome::Complete);
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert_eq!(
            hits.into_keys().collect::<Vec<_>>(),
            [PathBuf::from("needle-local")]
        );
        SNAPSHOTS.lock().unwrap().remove(&root);
        Ok(())
    }

    #[test]
    fn stopped_rebuild_does_not_publish_a_snapshot_and_root_removal_discards_coverage()
    -> std::io::Result<()> {
        let _test = SNAPSHOT_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("selected");
        fs::create_dir(&root)?;
        if eligible_root(&root, &|| true).is_none() {
            return Ok(());
        }
        fs::write(root.join("needle-before-stop"), "")?;
        let outcome = search(
            &root,
            &SearchMatcher::new("needle"),
            &|| true,
            &mut |_, _| false,
            &SearchProgress::default(),
        );
        assert_eq!(outcome, SearchOutcome::Stopped);
        assert!(!SNAPSHOTS.lock().unwrap().contains_key(&root));

        fs::rename(root.join("needle-before-stop"), root.join("needle-current"))?;
        let (outcome, source, hits) = query(&root, "needle");
        assert_eq!(outcome, SearchOutcome::Complete);
        assert_eq!(source, SearchSource::DirectIndexRebuild);
        assert_eq!(
            hits.into_keys().collect::<Vec<_>>(),
            [PathBuf::from("needle-current")]
        );
        assert!(matches!(
            query(&root, "needle").1,
            SearchSource::Indexed { .. }
        ));

        fs::rename(&root, fixture.path().join("removed"))?;
        let (outcome, source, hits) = query(&root, "needle");
        assert_eq!(outcome, SearchOutcome::Unavailable);
        assert_eq!(source, SearchSource::IndexDegraded);
        assert!(hits.is_empty());
        assert!(!SNAPSHOTS.lock().unwrap().contains_key(&root));
        Ok(())
    }
}
