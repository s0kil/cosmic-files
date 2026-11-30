use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, ReadDir};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::item::SearchItem;
use crate::location::SearchLocation;
use crate::scan::uri_to_path;
use crate::search_match::{RankKey, SearchMatcher};
use crate::storage::DirectoryIdentity;
#[cfg(feature = "gvfs")]
use crate::trash::{TrashWalk, visit_trash_entries};

#[cfg(all(feature = "experimental-search-index", target_os = "linux"))]
mod index;
mod session;
pub(crate) use session::SearchRun;
pub use session::{
    SearchFilter, SearchKind, SearchModified, SearchPhase, SearchSource, SearchTraversal,
    SearchUpdate,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SearchOutcome {
    Complete,
    Partial,
    Stopped,
    Inaccessible,
    Unavailable,
}

#[derive(Default)]
struct SearchProgress {
    #[cfg(all(feature = "experimental-search-index", target_os = "linux"))]
    allow_index: bool,
    source: Cell<SearchSource>,
    excluded_mounts: Cell<usize>,
    track_directory_identity: bool,
    expected_directory_identity: Option<DirectoryIdentity>,
    directory_identity: RefCell<Option<DirectoryIdentity>>,
}

impl SearchProgress {
    fn observe_directory(&self, root: &Path, metadata: &fs::Metadata) -> Result<(), SearchOutcome> {
        if self.track_directory_identity {
            let observed = DirectoryIdentity::from_metadata(root, metadata);
            if self.expected_directory_identity.is_some()
                && self.expected_directory_identity != observed
            {
                return Err(SearchOutcome::Unavailable);
            }
            self.directory_identity.replace(observed);
        }
        Ok(())
    }
}
fn root_error(error: io::Error) -> SearchOutcome {
    if error.kind() == ErrorKind::PermissionDenied {
        SearchOutcome::Inaccessible
    } else {
        SearchOutcome::Unavailable
    }
}

struct Directory {
    entries: ReadDir,
    hidden: Box<[String]>,
}

impl Directory {
    fn open(path: &Path, show_hidden: bool, running: &impl Fn() -> bool) -> io::Result<Self> {
        let entries = fs::read_dir(path)?;
        let hidden = if show_hidden {
            Box::default()
        } else {
            hidden_manifest(path, running)
        };
        Ok(Self { entries, hidden })
    }
}

fn hidden_manifest(path: &Path, running: &impl Fn() -> bool) -> Box<[String]> {
    let manifest = path.join(".hidden");
    if !running() || !fs::symlink_metadata(&manifest).is_ok_and(|metadata| metadata.is_file()) {
        return Box::default();
    }
    let mut hidden = super::path::parse_hidden_file_while(&manifest, running);
    hidden.sort_unstable();
    hidden
}

fn starts_with_dot(name: &OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

fn hidden_by_manifest(name: &OsStr, hidden: &[String]) -> bool {
    name.to_str().is_some_and(|name| {
        hidden
            .binary_search_by(|entry| entry.as_str().cmp(name))
            .is_ok()
    })
}

#[cfg_attr(
    not(all(feature = "experimental-search-index", target_os = "linux")),
    allow(dead_code)
)]
enum WalkObservation<'a> {
    Directory(&'a Path),
    Entry(&'a Path),
}

struct PathSearch<'a> {
    root: &'a Path,
    show_hidden: bool,
    traversal: SearchTraversal,
    mount_paths: HashSet<PathBuf>,
}

impl<'a> PathSearch<'a> {
    fn new(
        root: &'a Path,
        show_hidden: bool,
        traversal: SearchTraversal,
        running: &impl Fn() -> bool,
    ) -> Self {
        #[cfg(target_os = "linux")]
        let mount_paths = {
            if !running() {
                HashSet::new()
            } else {
                let resolved = root.canonicalize();
                if running() {
                    crate::storage::nested_mount_paths(root, resolved.as_deref().unwrap_or(root))
                } else {
                    HashSet::new()
                }
            }
        };
        #[cfg(not(target_os = "linux"))]
        let mount_paths = {
            let _ = running;
            HashSet::new()
        };
        Self {
            root,
            show_hidden,
            traversal,
            mount_paths,
        }
    }
}

fn search_path(
    search: &PathSearch<'_>,
    matcher: &SearchMatcher,
    progress: &SearchProgress,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
    mut observe: Option<&mut dyn FnMut(WalkObservation<'_>) -> bool>,
) -> SearchOutcome {
    let PathSearch {
        root,
        show_hidden,
        traversal,
        ref mount_paths,
    } = *search;
    if !running() {
        return SearchOutcome::Stopped;
    }
    let metadata = fs::metadata(root);
    if !running() {
        return SearchOutcome::Stopped;
    }
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(error) => return root_error(error),
    };
    let observed = progress.observe_directory(root, &metadata);
    if !running() {
        return SearchOutcome::Stopped;
    }
    if let Err(outcome) = observed {
        return outcome;
    }
    #[cfg(unix)]
    let root_device = metadata.dev();
    if let Some(capture) = observe.as_mut() {
        if !capture(WalkObservation::Directory(root)) {
            observe = None;
        }
        if !running() {
            return SearchOutcome::Stopped;
        }
    }
    let root = Directory::open(root, show_hidden, running);
    if !running() {
        return SearchOutcome::Stopped;
    }
    let root = match root {
        Ok(directory) => directory,
        Err(error) => return root_error(error),
    };

    let mut directories = vec![root];
    let mut outcome = SearchOutcome::Complete;
    while let Some(directory) = directories.last_mut() {
        if !running() {
            return SearchOutcome::Stopped;
        }
        let entry = directory.entries.next();
        if !running() {
            return SearchOutcome::Stopped;
        }
        let Some(entry) = entry else {
            directories.pop();
            continue;
        };
        let Ok(entry) = entry else {
            outcome = SearchOutcome::Partial;
            continue;
        };
        let name = entry.file_name();
        if !show_hidden && (starts_with_dot(&name) || hidden_by_manifest(&name, &directory.hidden))
        {
            continue;
        }

        let path = entry.path();
        if mount_paths.contains(&path) {
            progress
                .excluded_mounts
                .set(progress.excluded_mounts.get() + 1);
            continue;
        }
        let quality = matcher.match_name(&name);
        if !running() {
            return SearchOutcome::Stopped;
        }
        let file_type = entry.file_type();
        if !running() {
            return SearchOutcome::Stopped;
        }
        let file_type = match file_type {
            Ok(file_type) => file_type,
            Err(_) => {
                outcome = SearchOutcome::Partial;
                continue;
            }
        };
        if quality.is_none() && !file_type.is_dir() && observe.is_none() {
            continue;
        }

        if quality.is_none() && !file_type.is_dir() {
            if observe
                .as_mut()
                .is_some_and(|capture| !capture(WalkObservation::Entry(&path)))
            {
                observe = None;
            }
            continue;
        }
        let metadata = entry.metadata();
        if !running() {
            return SearchOutcome::Stopped;
        }
        let metadata = match metadata {
            Ok(metadata) => metadata,
            Err(_) => {
                outcome = SearchOutcome::Partial;
                continue;
            }
        };
        // Directory entries on this filesystem can descend. A symlink's own name
        // can match, but traversal never follows its target.
        if file_type.is_dir() && metadata.is_dir() {
            #[cfg(unix)]
            if metadata.dev() != root_device {
                progress
                    .excluded_mounts
                    .set(progress.excluded_mounts.get() + 1);
                continue;
            }
            if traversal == SearchTraversal::Recursive {
                if let Some(capture) = observe.as_mut() {
                    if !capture(WalkObservation::Directory(&path)) {
                        observe = None;
                    }
                    if !running() {
                        return SearchOutcome::Stopped;
                    }
                }
                let child = Directory::open(&path, show_hidden, running);
                if !running() {
                    return SearchOutcome::Stopped;
                }
                match child {
                    Ok(child) => directories.push(child),
                    Err(_) => outcome = SearchOutcome::Partial,
                }
            }
        }
        if observe
            .as_mut()
            .is_some_and(|capture| !capture(WalkObservation::Entry(&path)))
        {
            observe = None;
        }
        if let Some(quality) = quality {
            let rank = RankKey::new(path.clone(), quality, metadata.modified().ok());
            let item = SearchItem::Path(path, name.to_string_lossy().into_owned(), metadata);
            if !hit(rank, item) {
                return SearchOutcome::Stopped;
            }
        }
    }
    outcome
}

fn search_recents(
    matcher: &SearchMatcher,
    show_hidden: bool,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    use recently_used_xbel::Error;
    let recent_files = recently_used_xbel::parse_file();
    if !running() {
        return SearchOutcome::Stopped;
    }
    let recent_files = match recent_files {
        Ok(recent_files) => recent_files,
        Err(Error::DoesNotExist) => return SearchOutcome::Complete,
        Err(Error::Read(error)) if error.kind() == ErrorKind::NotFound => {
            return SearchOutcome::Complete;
        }
        Err(Error::Read(error)) => return root_error(error),
        Err(_) => return SearchOutcome::Unavailable,
    };

    let paths = recent_files
        .bookmarks
        .into_iter()
        .filter_map(|bookmark| uri_to_path(bookmark.href));
    search_recent_paths(paths, matcher, show_hidden, running, hit)
}

fn search_recent_paths(
    paths: impl IntoIterator<Item = PathBuf>,
    matcher: &SearchMatcher,
    show_hidden: bool,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    let mut seen = HashSet::new();
    let mut manifests = HashMap::new();
    let mut outcome = SearchOutcome::Complete;
    for path in paths {
        if !running() {
            return SearchOutcome::Stopped;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        if !show_hidden && starts_with_dot(name) {
            continue;
        }
        let Some(quality) = matcher.match_name(name) else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        if !show_hidden && let Some(parent) = path.parent() {
            let entries = manifests
                .entry(parent.to_path_buf())
                .or_insert_with(|| hidden_manifest(parent, running));
            if hidden_by_manifest(name, entries) {
                continue;
            }
        }
        if !running() {
            return SearchOutcome::Stopped;
        }
        let metadata = path.metadata();
        if !running() {
            return SearchOutcome::Stopped;
        }
        let metadata = match metadata {
            Ok(metadata) => metadata,
            // Recents may intentionally retain an entry after a file is removed.
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                outcome = SearchOutcome::Partial;
                continue;
            }
        };
        let rank = RankKey::new(path.clone(), quality, metadata.modified().ok());
        let name = name.to_string_lossy().into_owned();
        if !hit(rank, SearchItem::Path(path, name, metadata)) {
            return SearchOutcome::Stopped;
        }
    }
    outcome
}

#[cfg(feature = "gvfs")]
fn search_trash(
    matcher: &SearchMatcher,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    match visit_trash_entries(false, running, |entry| {
        let Some(quality) = matcher.match_name(&entry.name) else {
            return true;
        };
        let (identity, size) = entry.search_info();
        let rank = RankKey::with_name(identity, &entry.name, quality, entry.time_deleted);
        hit(rank, SearchItem::Trash(entry, size))
    }) {
        Ok(TrashWalk::Complete) => SearchOutcome::Complete,
        Ok(TrashWalk::Partial) => SearchOutcome::Partial,
        Ok(TrashWalk::Stopped) => SearchOutcome::Stopped,
        Err(error) if error.matches(gio::IOErrorEnum::PermissionDenied) => {
            SearchOutcome::Inaccessible
        }
        Err(_) => SearchOutcome::Unavailable,
    }
}

pub(crate) fn walk_search(
    location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    running: impl Fn() -> bool,
    hit: impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    walk_search_scoped(
        location,
        term,
        show_hidden,
        SearchTraversal::Recursive,
        running,
        hit,
    )
}

fn walk_search_scoped(
    location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    traversal: SearchTraversal,
    running: impl Fn() -> bool,
    hit: impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    walk_search_with_progress(
        location,
        term,
        show_hidden,
        traversal,
        &SearchProgress::default(),
        running,
        hit,
    )
}

fn walk_search_with_progress(
    location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    traversal: SearchTraversal,
    progress: &SearchProgress,
    running: impl Fn() -> bool,
    mut hit: impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    let matcher = SearchMatcher::new(term);
    if !running() {
        return SearchOutcome::Stopped;
    }
    if matcher.is_empty() {
        return SearchOutcome::Complete;
    }
    match location {
        SearchLocation::Path(root) => {
            #[cfg(all(feature = "experimental-search-index", target_os = "linux"))]
            if !show_hidden
                && traversal == SearchTraversal::Recursive
                && progress.allow_index
                && index::enabled_for(root)
            {
                return index::search(root, &matcher, &running, &mut hit, progress);
            }
            search_path(
                &PathSearch::new(root, show_hidden, traversal, &running),
                &matcher,
                progress,
                &running,
                &mut hit,
                None,
            )
        }
        SearchLocation::Recents => search_recents(&matcher, show_hidden, &running, &mut hit),
        #[cfg(feature = "gvfs")]
        SearchLocation::Trash => search_trash(&matcher, &running, &mut hit),
        #[cfg(not(feature = "gvfs"))]
        SearchLocation::Trash => SearchOutcome::Unavailable,
    }
}

pub fn scan_search<F: Fn(SearchItem) -> bool + Sync>(
    search_location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    callback: F,
) {
    walk_search(
        search_location,
        term,
        show_hidden,
        || true,
        |_, item| callback(item),
    );
}

#[cfg(test)]
mod tests;
