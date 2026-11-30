use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::IconSizes;
use crate::item::{self, FsKind, Item};
use crate::localize::LANGUAGE_SORTER;
use crate::trash::item_from_trash_child;

const LARGE_LISTING_SORT_MIN: usize = 4096;

fn sort_items(items: &mut [Item]) {
    if items.len() < LARGE_LISTING_SORT_MIN {
        items.sort_unstable_by(|a, b| match (a.metadata.is_dir(), b.metadata.is_dir()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => LANGUAGE_SORTER.compare(&a.display_name, &b.display_name),
        });
    } else {
        sort_large_listing(items);
    }
}

fn sort_large_listing(items: &mut [Item]) {
    items.sort_by_cached_key(|item| {
        let mut name_key = Vec::new();
        let Ok(()) = LANGUAGE_SORTER.write_sort_key_to(&item.display_name, &mut name_key);
        (!item.metadata.is_dir(), name_key)
    });
}

// parse .hidden file and return files path
pub fn parse_hidden_file(path: &PathBuf) -> Box<[String]> {
    parse_hidden_file_while(path, || true)
}

pub(super) fn parse_hidden_file_while(path: &Path, running: impl Fn() -> bool) -> Box<[String]> {
    if !running() {
        return Default::default();
    }
    let Ok(file) = File::open(path) else {
        return Default::default();
    };

    let mut lines = BufReader::new(file).lines();
    std::iter::from_fn(|| if running() { lines.next() } else { None })
        .map_while(Result::ok)
        .filter_map(|line| {
            let line = line.trim();
            (!line.is_empty()).then_some(line.to_owned())
        })
        .collect()
}

pub fn scan_path(tab_path: &PathBuf, sizes: IconSizes) -> Vec<Item> {
    scan_path_checked(tab_path, sizes).unwrap_or_default()
}

#[derive(Default)]
struct ScanTimings {
    enumerate: Duration,
    metadata: Duration,
    mime: Duration,
    build: Duration,
    sort: Duration,
}

fn measure<T>(time: Option<&mut Duration>, work: impl FnOnce() -> T) -> T {
    let Some(time) = time else { return work() };
    let started = Instant::now();
    let result = work();
    *time += started.elapsed();
    result
}

pub(crate) fn scan_path_checked(tab_path: &PathBuf, sizes: IconSizes) -> io::Result<Vec<Item>> {
    let mut timings = log::log_enabled!(target: "cosmic_files::listing", log::Level::Trace)
        .then(ScanTimings::default);
    let started = timings.as_ref().map(|_| Instant::now());
    let mut items = Vec::new();
    let mut hidden_files = Box::from([]);
    let mut remote_scannable = false;

    #[cfg(feature = "gvfs")]
    {
        if let Ok(path_meta) = measure(
            timings.as_mut().map(|timings| &mut timings.metadata),
            || fs::metadata(tab_path),
        ) && FsKind::new(&path_meta) == FsKind::Gvfs
        {
            let file = gio::File::for_path(tab_path);

            // gio crate expects a comma delimited string
            let attr_string = [
                gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME.as_str(),
                gio::FILE_ATTRIBUTE_TIME_MODIFIED.as_str(),
                gio::FILE_ATTRIBUTE_STANDARD_SIZE.as_str(),
                gio::FILE_ATTRIBUTE_STANDARD_TYPE.as_str(),
                gio::FILE_ATTRIBUTE_STANDARD_NAME.as_str(),
            ]
            .join(",");

            match measure(
                timings.as_mut().map(|timings| &mut timings.enumerate),
                || {
                    gio::prelude::FileExt::enumerate_children(
                        &file,
                        attr_string.as_str(),
                        gio::FileQueryInfoFlags::NONE,
                        gio::Cancellable::NONE,
                    )
                },
            ) {
                Ok(res) => {
                    remote_scannable = true;
                    let mut children = res.into_iter();
                    while let Some(file) = measure(
                        timings.as_mut().map(|timings| &mut timings.enumerate),
                        || children.next(),
                    ) {
                        let Ok(file) = file else { continue };
                        let build_started = started.map(|_| Instant::now());
                        items.push(item::item_from_gvfs_info_for_scan(
                            tab_path.join(file.name()),
                            file,
                            sizes,
                            timings.as_mut().map(|timings| &mut timings.mime),
                        ));
                        if let (Some(timings), Some(build_started)) = (&mut timings, build_started)
                        {
                            timings.build += build_started.elapsed();
                        }
                    }
                }
                Err(err) => {
                    log::warn!(
                        "could not enumerate {} via gio: {}",
                        tab_path.display(),
                        err
                    );
                }
            }
        }
    }

    if !remote_scannable {
        match measure(
            timings.as_mut().map(|timings| &mut timings.enumerate),
            || fs::read_dir(tab_path),
        ) {
            Ok(mut entries) => {
                let trash = crate::trash::is_trash_path(tab_path);
                while let Some(entry_res) = measure(
                    timings.as_mut().map(|timings| &mut timings.enumerate),
                    || entries.next(),
                ) {
                    let Ok(entry) = entry_res.inspect_err(|err| {
                        log::warn!("failed to read entry in {}: {}", tab_path.display(), err)
                    }) else {
                        continue;
                    };

                    let path = entry.path();

                    let name = match entry.file_name().into_string() {
                        Ok(name) => name,
                        Err(name) if !trash => name.to_string_lossy().into_owned(),
                        Err(name) => {
                            log::warn!(
                                "failed to parse entry at {}: {:?} is not valid UTF-8",
                                path.display(),
                                name
                            );
                            continue;
                        }
                    };

                    if name == ".hidden" && path.is_file() {
                        hidden_files = parse_hidden_file(&path);
                    }

                    let metadata = measure(
                        timings.as_mut().map(|timings| &mut timings.metadata),
                        || {
                            if trash {
                                fs::metadata(&path)
                            } else {
                                entry.metadata()
                            }
                        },
                    )
                    .inspect_err(|err| {
                        log::warn!(
                            "failed to read metadata for entry at {}: {}",
                            path.display(),
                            err
                        )
                    });
                    let Ok(metadata) = metadata else { continue };

                    let (metadata, link_metadata) = if trash {
                        (metadata, None)
                    } else if metadata.file_type().is_symlink() {
                        let target = measure(
                            timings.as_mut().map(|timings| &mut timings.metadata),
                            || fs::metadata(&path),
                        )
                        .inspect_err(|err| {
                            log::warn!(
                                "failed to read symlink target metadata for {}: {}",
                                path.display(),
                                err
                            )
                        });
                        let Ok(target) = target else { continue };
                        (target, Some(metadata))
                    } else {
                        (metadata, None)
                    };
                    let build_started = started.map(|_| Instant::now());
                    if trash {
                        items.extend(item_from_trash_child(path, name, metadata, sizes));
                    } else {
                        items.push(item::item_from_scanned_entry(
                            path,
                            name,
                            metadata,
                            link_metadata,
                            sizes,
                            timings.as_mut().map(|timings| &mut timings.mime),
                        ));
                    }
                    if let (Some(timings), Some(build_started)) = (&mut timings, build_started) {
                        timings.build += build_started.elapsed();
                    }
                }
            }
            Err(err) => {
                log::warn!("failed to read directory {}: {}", tab_path.display(), err);
                return Err(err);
            }
        }
    }
    measure(timings.as_mut().map(|timings| &mut timings.sort), || {
        sort_items(&mut items)
    });
    if !hidden_files.is_empty() {
        for item in &mut items {
            let name = match item.path_opt().and_then(|path| path.file_name()) {
                Some(name) => name.to_str(),
                None => Some(item.name.as_str()),
            };
            if name.is_some_and(|name| hidden_files.iter().any(|hidden| hidden == name)) {
                item.hidden = true;
            }
        }
    }
    if let (Some(timings), Some(started)) = (timings, started) {
        log::trace!(target: "cosmic_files::listing", "listing phase=scan backend={} items={} enumerate_us={} metadata_us={} mime_us={} build_us={} sort_us={} total_us={}",
            if remote_scannable { "gvfs" } else { "posix" }, items.len(),
            timings.enumerate.as_micros(), timings.metadata.as_micros(), timings.mime.as_micros(),
            timings.build.saturating_sub(timings.mime).as_micros(), timings.sort.as_micros(), started.elapsed().as_micros());
    }
    Ok(items)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn cached_listing_keys_match_locale_order_and_keep_directories_first() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for name in ["item 2", "item 10", "é", "e\u{301}", "ü", "文件", "あ"] {
            File::create(root.path().join(name))?;
        }
        fs::create_dir(root.path().join("zz directory"))?;
        fs::create_dir(root.path().join("a directory"))?;
        let baseline = scan_path_checked(&root.path().to_path_buf(), IconSizes::default())?;
        let mut cached = baseline.clone();
        cached.reverse();
        sort_large_listing(&mut cached);
        for (ordinary, keyed) in baseline.iter().zip(&cached) {
            assert_eq!(ordinary.metadata.is_dir(), keyed.metadata.is_dir());
            assert_eq!(
                LANGUAGE_SORTER.compare(&ordinary.display_name, &keyed.display_name),
                Ordering::Equal
            );
        }
        Ok(())
    }

    #[test]
    fn scanned_symlink_keeps_leaf_metadata_and_displays_target_kind() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let target = root.path().join("target-directory");
        let link = root.path().join("link");
        fs::create_dir(&target)?;
        std::os::unix::fs::symlink(&target, &link)?;
        let items = scan_path_checked(&root.path().to_path_buf(), IconSizes::default())?;
        let link_item = items
            .iter()
            .find(|item| item.path_opt() == Some(&link))
            .unwrap();
        assert!(link_item.metadata.is_dir());
        assert!(
            link_item
                .metadata
                .path_entry_metadata()
                .is_some_and(|metadata| metadata.file_type().is_symlink())
        );
        Ok(())
    }
}
