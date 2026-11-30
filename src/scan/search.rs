use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, ReadDir};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::item::SearchItem;
use crate::location::SearchLocation;
use crate::scan::{parse_hidden_file, uri_to_path};
use crate::search_match::{RankKey, SearchMatcher};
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
    fn open(path: &Path, show_hidden: bool) -> io::Result<Self> {
        let entries = fs::read_dir(path)?;
        let mut hidden = Box::default();
        if !show_hidden {
            let manifest = path.join(".hidden");
            if fs::symlink_metadata(&manifest).is_ok_and(|metadata| metadata.is_file()) {
                hidden = parse_hidden_file(&manifest);
                hidden.sort_unstable();
            }
        }
        Ok(Self { entries, hidden })
    }
}

#[cfg_attr(
    not(all(feature = "experimental-search-index", target_os = "linux")),
    allow(dead_code)
)]
enum WalkObservation<'a> {
    Directory(&'a Path),
    Entry(&'a Path),
}

fn search_path(
    root: &Path,
    matcher: &SearchMatcher,
    show_hidden: bool,
    traversal: SearchTraversal,
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
    mut observe: Option<&mut dyn FnMut(WalkObservation<'_>) -> bool>,
) -> SearchOutcome {
    #[cfg(target_os = "linux")]
    let mount_paths = crate::storage::nested_mount_paths(root);
    #[cfg(unix)]
    let root_device = match fs::metadata(root) {
        Ok(metadata) => metadata.dev(),
        Err(error) => return root_error(error),
    };
    if observe
        .as_mut()
        .is_some_and(|capture| !capture(WalkObservation::Directory(root)))
    {
        observe = None;
    }
    let root = match Directory::open(root, show_hidden) {
        Ok(directory) => directory,
        Err(error) => return root_error(error),
    };

    let mut directories = vec![root];
    let mut outcome = SearchOutcome::Complete;
    while let Some(directory) = directories.last_mut() {
        if !running() {
            return SearchOutcome::Stopped;
        }
        let Some(entry) = directory.entries.next() else {
            directories.pop();
            continue;
        };
        let Ok(entry) = entry else {
            outcome = SearchOutcome::Partial;
            continue;
        };
        let name = entry.file_name();
        if !show_hidden
            && (name.as_encoded_bytes().first() == Some(&b'.')
                || name.to_str().is_some_and(|name| {
                    directory
                        .hidden
                        .binary_search_by(|hidden| hidden.as_str().cmp(name))
                        .is_ok()
                }))
        {
            continue;
        }

        let quality = matcher.match_name(&name);
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => {
                outcome = SearchOutcome::Partial;
                continue;
            }
        };
        if quality.is_none() && !file_type.is_dir() && observe.is_none() {
            continue;
        }

        let path = entry.path();
        #[cfg(target_os = "linux")]
        if mount_paths.contains(&path) {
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
        let metadata = match entry.metadata() {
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
                continue;
            }
            if traversal == SearchTraversal::Recursive {
                if !running() {
                    return SearchOutcome::Stopped;
                }
                if observe
                    .as_mut()
                    .is_some_and(|capture| !capture(WalkObservation::Directory(&path)))
                {
                    observe = None;
                }
                match Directory::open(&path, show_hidden) {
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
    running: &impl Fn() -> bool,
    hit: &mut impl FnMut(RankKey, SearchItem) -> bool,
) -> SearchOutcome {
    use recently_used_xbel::Error;
    let recent_files = match recently_used_xbel::parse_file() {
        Ok(recent_files) => recent_files,
        Err(Error::DoesNotExist) => return SearchOutcome::Complete,
        Err(Error::Read(error)) if error.kind() == ErrorKind::NotFound => {
            return SearchOutcome::Complete;
        }
        Err(Error::Read(error)) => return root_error(error),
        Err(_) => return SearchOutcome::Unavailable,
    };

    let mut seen = HashSet::new();
    let mut outcome = SearchOutcome::Complete;
    for bookmark in recent_files.bookmarks {
        if !running() {
            return SearchOutcome::Stopped;
        }
        let Some(path) = uri_to_path(bookmark.href) else {
            continue;
        };
        let Some(name) = path.file_name() else {
            continue;
        };
        let Some(quality) = matcher.match_name(name) else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let metadata = match path.metadata() {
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
    walk_search_with_source(location, term, show_hidden, traversal, None, running, hit)
}

fn walk_search_with_source(
    location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    traversal: SearchTraversal,
    _source: Option<&Cell<SearchSource>>,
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
                && let Some(source) = _source
                && index::enabled_for(root)
            {
                return index::search(root, &matcher, &running, &mut hit, source);
            }
            search_path(
                root,
                &matcher,
                show_hidden,
                traversal,
                &running,
                &mut hit,
                None,
            )
        }
        SearchLocation::Recents => search_recents(&matcher, &running, &mut hit),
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
