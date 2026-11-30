use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::config::IconSizes;
use crate::item::{self, FsKind, Item};
use crate::localize::LANGUAGE_SORTER;
use crate::trash::item_from_trash_child;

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

pub(crate) fn scan_path_checked(tab_path: &PathBuf, sizes: IconSizes) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut hidden_files = Box::from([]);
    let mut remote_scannable = false;

    #[cfg(feature = "gvfs")]
    {
        if let Ok(path_meta) = fs::metadata(tab_path)
            && FsKind::new(&path_meta) == FsKind::Gvfs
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

            match gio::prelude::FileExt::enumerate_children(
                &file,
                attr_string.as_str(),
                gio::FileQueryInfoFlags::NONE,
                gio::Cancellable::NONE,
            ) {
                Ok(res) => {
                    remote_scannable = true;
                    items = res
                        .filter_map(|file| {
                            let file = file.ok()?;
                            Some(item::item_from_gvfs_info(
                                tab_path.join(file.name()),
                                file,
                                sizes,
                            ))
                        })
                        .collect();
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
        match fs::read_dir(tab_path) {
            Ok(entries) => {
                let trash = crate::trash::is_trash_path(tab_path);
                items = entries
                    .filter_map(|entry_res| {
                        let entry = entry_res
                            .inspect_err(|err| {
                                log::warn!(
                                    "failed to read entry in {}: {}",
                                    tab_path.display(),
                                    err
                                )
                            })
                            .ok()?;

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
                                return None;
                            }
                        };

                        if name == ".hidden" && path.is_file() {
                            hidden_files = parse_hidden_file(&path);
                        }

                        let metadata = if trash {
                            fs::metadata(&path)
                        } else {
                            entry.metadata()
                        }
                        .inspect_err(|err| {
                            log::warn!(
                                "failed to read metadata for entry at {}: {}",
                                path.display(),
                                err
                            )
                        })
                        .ok()?;

                        if trash {
                            item_from_trash_child(path, name, metadata, sizes)
                        } else if metadata.file_type().is_symlink() {
                            let target = fs::metadata(&path)
                                .inspect_err(|err| {
                                    log::warn!(
                                        "failed to read symlink target metadata for {}: {}",
                                        path.display(),
                                        err
                                    )
                                })
                                .ok()?;
                            Some(item::item_from_symlink_entry(
                                path, name, target, metadata, sizes,
                            ))
                        } else {
                            Some(item::item_from_entry(path, name, metadata, sizes))
                        }
                    })
                    .collect();
            }
            Err(err) => {
                log::warn!("failed to read directory {}: {}", tab_path.display(), err);
                return Err(err);
            }
        }
    }
    items.sort_unstable_by(|a, b| match (a.metadata.is_dir(), b.metadata.is_dir()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => LANGUAGE_SORTER.compare(&a.display_name, &b.display_name),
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
    Ok(items)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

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
