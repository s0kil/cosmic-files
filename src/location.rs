use std::path::{self, PathBuf};
use std::time::Instant;
use std::{fmt, fs, io};

use crate::config::{DesktopConfig, IconSizes};
use crate::fl;
use crate::item::{Item, folder_name, item_from_path};
use crate::mounter::MOUNTERS;
use crate::scan::{scan_desktop, scan_network_checked, scan_path_checked, scan_recents};
use crate::trash::{Trash, TrashExt};

fn lexical_folder_name(path: &path::Path) -> (String, bool) {
    match path.file_name() {
        Some(_) if path == crate::home_dir() => (fl!("home"), true),
        Some(name) => (
            name.to_str()
                .map(Item::display_name)
                .unwrap_or_else(|| name.to_string_lossy().into_owned()),
            false,
        ),
        None => (fl!("filesystem"), false),
    }
}

#[derive(Clone, Debug)]
pub struct EditLocation {
    pub location: Location,
    pub completions: Option<Vec<(String, PathBuf)>>,
    pub selected: Option<usize>,
}

impl EditLocation {
    pub fn resolve(&self) -> Option<Location> {
        if let Location::Network(uri, ..) = &self.location {
            MOUNTERS
                .values()
                .find_map(|mounter| mounter.dir_info(uri))
                .map(|(uri, display_name, path_opt)| Location::Network(uri, display_name, path_opt))
        } else {
            let Some(selected) = self.selected else {
                return Some(self.location.clone());
            };
            let completions = self.completions.as_ref()?;
            let completion = completions.get(selected)?;
            Some(self.location.with_path(completion.1.clone()))
        }
    }

    pub fn select(&mut self, forwards: bool) {
        if let Some(completions) = &self.completions {
            if completions.is_empty() {
                self.selected = None;
            } else {
                let mut selected = if forwards {
                    self.selected.and_then(|x| x.checked_add(1)).unwrap_or(0)
                } else {
                    self.selected
                        .and_then(|x| x.checked_sub(1))
                        .unwrap_or(completions.len() - 1)
                };
                if selected >= completions.len() {
                    selected = 0;
                }
                self.selected = Some(selected);

                // Automatically resolve if there is only one completion
                if completions.len() == 1
                    && let Some(resolved) = self.resolve()
                {
                    self.location = resolved;
                    self.selected = None;
                }
            }
        } else {
            self.selected = None;
        }
    }
}

impl From<Location> for EditLocation {
    fn from(location: Location) -> Self {
        Self {
            location,
            completions: None,
            selected: None,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Location {
    Desktop(PathBuf, String, DesktopConfig),
    Network(String, String, Option<PathBuf>),
    Path(PathBuf),
    Recents,
    Search(SearchLocation, String, bool, Instant),
    Trash,
}

#[derive(Clone, Debug)]
pub struct ScannedLocation {
    pub location: Location,
    pub ancestors: Vec<(Location, String)>,
    pub title: String,
    pub parent: Option<Box<Item>>,
    pub items: Vec<Item>,
    pub error: Option<io::ErrorKind>,
    pub(crate) directory_identity: Option<crate::storage::DirectoryIdentity>,
}

impl ScannedLocation {
    pub(crate) fn with_directory_identity(mut self) -> Self {
        if self.error.is_none()
            && let Some(path) = self.location.path_opt()
            && let Some(metadata) = self
                .parent
                .as_ref()
                .and_then(|parent| parent.metadata.path_entry_metadata())
        {
            self.directory_identity =
                crate::storage::DirectoryIdentity::from_metadata(path, metadata);
        }
        self
    }
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Desktop(path, display, ..) => {
                write!(f, "{} on display {display}", path.display())
            }
            Self::Network(uri, ..) => write!(f, "{uri}"),
            Self::Path(path) => write!(f, "{}", path.display()),
            Self::Recents => write!(f, "recents"),
            Self::Search(location, term, ..) => {
                write!(f, "search {} for {}", location, term)
            }
            Self::Trash => write!(f, "trash"),
        }
    }
}

impl Location {
    pub fn normalize(&self) -> Self {
        if matches!(self, Location::Network(..)) {
            self.normalize_uri()
        } else {
            self.normalize_with_kind().0
        }
    }

    pub(crate) fn normalize_with_kind(&self) -> (Self, Option<bool>) {
        if matches!(self, Location::Network(..)) {
            return (
                self.normalize_uri(),
                self.path_opt().map(|path| path.is_dir()),
            );
        }
        let Some(path) = self.path_opt() else {
            return (self.clone(), None);
        };
        let mut path = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let is_dir = path.is_dir();
        if is_dir {
            path.push("");
        }
        (self.with_path(path), Some(is_dir))
    }

    pub(crate) fn normalize_uri(&self) -> Self {
        if let Location::Network(uri, ..) = self
            && !uri.ends_with('/')
        {
            return self.with_uri(format!("{uri}/"));
        }
        self.clone()
    }

    pub fn ancestors(&self) -> Vec<(Self, String)> {
        self.ancestors_with(lexical_folder_name)
    }

    fn ancestors_with(
        &self,
        name_for: impl Fn(&path::Path) -> (String, bool),
    ) -> Vec<(Self, String)> {
        self.path_opt().map_or_else(Default::default, |path| {
            path.ancestors()
                .scan(false, |found_home, ancestor| {
                    (!*found_home).then(|| {
                        let (name, is_home) = name_for(ancestor);
                        *found_home = is_home;
                        (self.with_path(ancestor.to_path_buf()), name)
                    })
                })
                .collect()
        })
    }

    pub(crate) fn resolved_names(&self) -> (Vec<(Self, String)>, String) {
        (
            self.ancestors_with(|path| folder_name(path)),
            self.title_with(|path| folder_name(path)),
        )
    }

    pub const fn path_opt(&self) -> Option<&PathBuf> {
        match self {
            Self::Desktop(path, ..) => Some(path),
            Self::Path(path) => Some(path),
            Self::Search(SearchLocation::Path(path), ..) => Some(path),
            Self::Network(_, _, path) => path.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn into_path_opt(self) -> Option<PathBuf> {
        match self {
            Self::Desktop(path, ..) => Some(path),
            Self::Path(path) => Some(path),
            Self::Search(SearchLocation::Path(path), ..) => Some(path),
            Self::Network(_, _, path) => path,
            _ => None,
        }
    }

    pub fn with_path(&self, path: PathBuf) -> Self {
        let path = Self::expand_tilde(path);
        match self {
            Self::Desktop(_, display, desktop_config) => {
                Self::Desktop(path, display.clone(), *desktop_config)
            }
            Self::Path(..) => Self::Path(path),
            Self::Search(SearchLocation::Path(_), term, show_hidden, time) => Self::Search(
                SearchLocation::Path(path),
                term.clone(),
                *show_hidden,
                *time,
            ),

            other => other.clone(),
        }
    }

    pub fn with_uri(&self, uri: String) -> Self {
        if let Self::Network(_, name, path) = self {
            Self::Network(uri, name.clone(), path.clone())
        } else {
            self.clone()
        }
    }

    pub fn scan(&self, sizes: IconSizes) -> (Option<Box<Item>>, Vec<Item>) {
        let (parent, items, _) = self.scan_checked(sizes);
        (parent, items)
    }

    pub(crate) fn scan_for_tab(&self, sizes: IconSizes) -> ScannedLocation {
        self.normalize().scan_normalized_for_tab(sizes)
    }

    pub(crate) fn scan_initial_path(&self, sizes: IconSizes, fallback: PathBuf) -> ScannedLocation {
        let Self::Path(path) = self else {
            return self.scan_for_tab(sizes);
        };
        match fs::canonicalize(path) {
            Ok(mut path) => {
                if path.is_dir() {
                    path.push("");
                }
                Self::Path(path).scan_normalized_for_tab(sizes)
            }
            Err(error) => {
                log::warn!(
                    "initial chooser path could not be resolved: {}",
                    error.kind()
                );
                Self::Path(fallback).scan_for_tab(sizes)
            }
        }
    }

    fn scan_normalized_for_tab(self, sizes: IconSizes) -> ScannedLocation {
        let location = self;
        let (parent, items, error) = location.scan_checked(sizes);
        let (ancestors, title) = if error.is_none() {
            location.resolved_names()
        } else {
            (location.ancestors(), location.title())
        };
        ScannedLocation {
            location,
            ancestors,
            title,
            parent,
            items,
            error,
            directory_identity: None,
        }
    }

    fn scan_checked(
        &self,
        sizes: IconSizes,
    ) -> (Option<Box<Item>>, Vec<Item>, Option<io::ErrorKind>) {
        let items = match self {
            Self::Desktop(path, display, desktop_config) => {
                Ok(scan_desktop(path, display, *desktop_config, sizes))
            }
            Self::Path(path) => scan_path_checked(path, sizes),
            Self::Search(..) => {
                // Search is done incrementally
                Ok(Vec::new())
            }
            Self::Trash => Ok(Trash::scan(sizes)),
            Self::Recents => Ok(scan_recents(sizes)),
            Self::Network(uri, _, _) => scan_network_checked(uri, sizes),
        };
        let items = match items {
            Ok(items) => items,
            Err(error) => return (None, Vec::new(), Some(error.kind())),
        };
        let parent_item_opt = match self.path_opt() {
            Some(path) => match item_from_path(path, sizes) {
                Ok(item) => Some(Box::new(item)),
                Err(err) => {
                    log::warn!("failed to get item for {}: {}", path.display(), err);
                    None
                }
            },
            //TODO: support other locations?
            None => None,
        };
        (parent_item_opt, items, None)
    }

    pub fn title(&self) -> String {
        self.title_with(lexical_folder_name)
    }

    fn title_with(&self, name_for: impl Fn(&path::Path) -> (String, bool)) -> String {
        match self {
            Self::Desktop(path, _, _) => {
                let (name, _) = name_for(path);
                name
            }
            Self::Path(path) => {
                let (name, _) = name_for(path);
                name
            }
            Self::Search(location, term, ..) => {
                let name = match location {
                    SearchLocation::Path(path) => name_for(path).0,
                    SearchLocation::Trash => fl!("trash"),
                    SearchLocation::Recents => fl!("recents"),
                };

                //TODO: translate
                format!("Search \"{term}\": {name}")
            }
            Self::Trash => {
                fl!("trash")
            }
            Self::Recents => {
                fl!("recents")
            }
            Self::Network(display_name, ..) => display_name.clone(),
        }
    }

    /// Expand a path that starts with "~" with the
    /// user's home directory
    pub fn expand_tilde(path: PathBuf) -> PathBuf {
        let mut components = path.components();
        match components.next() {
            Some(path::Component::Normal(os_str)) if os_str == "~" => {
                if let Some(home) = dirs::home_dir() {
                    home.join(components.as_path())
                } else {
                    path
                }
            }
            _ => path,
        }
    }

    pub(crate) fn search_scope(&self) -> Option<SearchLocation> {
        match self {
            Self::Search(scope, ..) => Some(scope.clone()),
            Self::Recents => Some(SearchLocation::Recents),
            Self::Trash => Some(SearchLocation::Trash),
            other => other.path_opt().cloned().map(SearchLocation::Path),
        }
    }

    pub fn is_trash(&self) -> bool {
        matches!(
            self,
            Location::Trash | Location::Search(SearchLocation::Trash, ..)
        )
    }

    pub fn is_recents(&self) -> bool {
        matches!(
            self,
            Location::Recents | Location::Search(SearchLocation::Recents, ..)
        )
    }

    /// Returns true if this location supports paste operations (not Trash)
    pub fn supports_paste(&self) -> bool {
        matches!(
            self,
            Self::Desktop(..)
                | Self::Path(..)
                | Self::Search(..)
                | Self::Recents
                | Self::Network(_, _, Some(_))
        )
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum SearchLocation {
    Path(PathBuf),
    Recents,
    Trash,
}

impl std::fmt::Display for SearchLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => write!(f, "{}", path.display()),
            Self::Recents => write!(f, "recents"),
            Self::Trash => write!(f, "trash"),
        }
    }
}
