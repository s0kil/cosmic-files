// SPDX-License-Identifier: GPL-3.0-only

use cosmic::widget::icon;
use mime_guess::Mime;
use rustc_hash::FxHashMap;
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

pub const FALLBACK_MIME_ICON: &str = "text-x-generic";

#[derive(Debug, Eq, Hash, PartialEq)]
struct MimeIconKey {
    mime: Mime,
    size: u16,
}

#[derive(Default)]
pub struct MimeIconCache {
    cache: FxHashMap<MimeIconKey, Option<icon::Handle>>,
    #[cfg(unix)]
    pub shared_mime_info: xdg_mime::SharedMimeInfo,
}

impl MimeIconCache {
    #[cfg(not(unix))]
    pub fn get(&mut self, _key: MimeIconKey) -> Option<icon::Handle> {
        None
    }

    #[cfg(unix)]
    fn get(&mut self, key: MimeIconKey) -> Option<icon::Handle> {
        self.cache
            .entry(key)
            .or_insert_with_key(|key| {
                let mut icon_names = self.shared_mime_info.lookup_icon_names(&key.mime);
                if icon_names.is_empty() {
                    return None;
                }
                let icon_name = icon_names.remove(0);
                let mut named = icon::from_name(icon_name).prefer_svg(true).size(key.size);
                if !icon_names.is_empty() {
                    let fallback_names =
                        icon_names.into_iter().map(std::borrow::Cow::from).collect();
                    named = named.fallback(Some(icon::IconFallback::Names(fallback_names)));
                }
                Some(named.handle())
            })
            .clone()
    }
}

pub static MIME_ICON_CACHE: LazyLock<Mutex<MimeIconCache>> =
    LazyLock::new(|| Mutex::new(MimeIconCache::default()));

#[cfg(not(unix))]
pub fn mime_for_path(
    path: impl AsRef<Path>,
    metadata_opt: Option<&fs::Metadata>,
    remote: bool,
) -> Mime {
    mime_guess::from_path(path).first_or_octet_stream()
}

#[cfg(unix)]
pub fn mime_for_path(
    path: impl AsRef<Path>,
    metadata_opt: Option<&fs::Metadata>,
    remote: bool,
) -> Mime {
    let path = path.as_ref();
    let mime_icon_cache = MIME_ICON_CACHE.lock().unwrap();
    let database = &mime_icon_cache.shared_mime_info;
    if !remote
        && metadata_opt.is_some_and(fs::Metadata::is_file)
        && let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str)
        && let [mime] = database.get_mime_types_from_file_name(name).as_slice()
        && *mime != mime_guess::mime::APPLICATION_OCTET_STREAM
    {
        // xdg-mime chooses this exact name match before it uses content data.
        // For files with ambiguous names, keep its full content classification.
        return mime.clone();
    }
    guess_mime(database, path, metadata_opt, remote)
}

#[cfg(unix)]
fn guess_mime(
    database: &xdg_mime::SharedMimeInfo,
    path: &Path,
    metadata_opt: Option<&fs::Metadata>,
    remote: bool,
) -> Mime {
    let mut gb = database.guess_mime_type();
    gb.zero_size(false);
    if remote {
        if let Some(file_name) = path.file_name().and_then(std::ffi::OsStr::to_str) {
            gb.file_name(file_name);
        }
    } else {
        gb.path(path);
    }
    if let Some(metadata) = metadata_opt {
        gb.metadata(metadata.clone());
    }
    let guess = gb.guess();
    let guessed_mime = guess.mime_type();

    /// Checks if the `Mime` is a special variant returned by `xdg-mime`.
    /// This includes directories, symlinks and zerosize files, which are returned as uncertain.
    fn is_special_mime(mime: &Mime) -> bool {
        *mime == "inode/directory" || *mime == "inode/symlink" || *mime == "application/x-zerosize"
    }

    // `xdg-mime-rs` sets the guess to uncertain if it returns special mime types.
    // The guess could also be uncertain on platforms without shared-mime-info.
    // Try mime_guess, but only if it is not one of the special mime types.
    if guess.uncertain() && (remote || !is_special_mime(guessed_mime)) {
        // If uncertain, try mime_guess. This could happen on platforms without shared-mime-info
        mime_guess::from_path(path).first_or_octet_stream()
    } else {
        guessed_mime.clone()
    }
}

pub fn mime_icon(mime: Mime, size: u16) -> icon::Handle {
    let mut mime_icon_cache = MIME_ICON_CACHE.lock().unwrap();
    match mime_icon_cache.get(MimeIconKey { mime, size }) {
        Some(handle) => handle,
        None => icon::from_name(FALLBACK_MIME_ICON)
            .prefer_svg(true)
            .size(size)
            .handle(),
    }
}

#[cfg(not(unix))]
pub fn parent_mime_types(_mime: &Mime) -> Option<Vec<Mime>> {
    None
}

#[cfg(unix)]
pub fn parent_mime_types(mime: &Mime) -> Option<Vec<Mime>> {
    let mime_icon_cache = MIME_ICON_CACHE.lock().unwrap();
    mime_icon_cache.shared_mime_info.get_parents_aliased(mime)
}

pub fn is_mime_subclass_of(mime_type: &Mime, base: &Mime) -> bool {
    let mime_icon_cache = MIME_ICON_CACHE.lock().unwrap();

    mime_icon_cache
        .shared_mime_info
        .mime_type_subclass(mime_type, base)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn filename_shortcut_preserves_content_and_special_type_resolution() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let png_header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
        for (name, data) in [
            ("unlabelled", png_header.as_slice()),
            ("looks-like.txt", png_header.as_slice()),
            ("empty.txt", b""),
            ("empty-unknown", b""),
            ("conflicting.ts", b"<TS version=\"2.1\"></TS>"),
            (
                "example.desktop",
                b"[Desktop Entry]\nName=Example\nType=Application\n",
            ),
            ("Makefile", b"all:\n\t@true\n"),
        ] {
            fs::write(directory.path().join(name), data)?;
        }
        fs::create_dir(directory.path().join("directory.png"))?;
        std::os::unix::fs::symlink("unlabelled", directory.path().join("link.png"))?;

        for entry in fs::read_dir(directory.path())? {
            let path = entry?.path();
            let entry_metadata = fs::symlink_metadata(&path)?;
            let target_metadata = fs::metadata(&path)?;
            for metadata in [Some(&entry_metadata), Some(&target_metadata), None] {
                for remote in [false, true] {
                    let expected = {
                        let cache = MIME_ICON_CACHE.lock().unwrap();
                        guess_mime(&cache.shared_mime_info, &path, metadata, remote)
                    };
                    assert_eq!(
                        mime_for_path(&path, metadata, remote),
                        expected,
                        "{}",
                        path.display()
                    );
                }
            }
        }
        Ok(())
    }
}
