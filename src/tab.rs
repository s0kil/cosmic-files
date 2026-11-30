#[cfg(feature = "desktop")]
use cosmic::desktop::fde::{DesktopEntry, get_languages_from_env};
use cosmic::iced::advanced::graphics;
use cosmic::iced::advanced::text::{self, Paragraph};
use cosmic::iced::alignment::Vertical;
use cosmic::iced::clipboard::dnd::DndAction;
use cosmic::iced::core::mouse::ScrollDelta;
use cosmic::iced::core::widget::tree;
use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::keyboard::Modifiers;
use cosmic::iced::widget::scrollable::{self, AbsoluteOffset, Viewport};
use cosmic::iced::widget::{rule, stack};
use cosmic::iced::{
    Alignment, Border, Color, ContentFit, Length, Point, Rectangle, Size, Subscription, Vector,
    padding, stream, window,
};
use cosmic::widget::menu::action::MenuAction;
use cosmic::widget::menu::key_bind::KeyBind;
use cosmic::widget::{self, DndDestination, DndSource, Id, RcElementWrapper, Widget, space};
use cosmic::{Apply, Element, cosmic_theme, font, theme};
use i18n_embed::LanguageLoader;
use icu::datetime::{DateTimeFormatter, fieldsets};
use mime_guess::{Mime, mime};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::hash::Hash;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;
use walkdir::WalkDir;

use crate::app::{Action, PreviewItem, PreviewKind};
use crate::clipboard::{ClipboardCopy, ClipboardKind, ClipboardPaste};
use crate::config::{
    ContextActionPreset, ICON_SCALE_MAX, ICON_SIZE_GRID, IconSizes, ListDensity, TabConfig,
    ThumbCfg,
};
use crate::dialog::{DialogItemFilter, DialogKind};
use crate::format_time::{FormatTime, date_time_formatter, format_time, time_formatter};
use crate::item::{
    ChecksumState, DirSize, FileChecksums, Item, ItemMetadata, ItemThumbnail, item_from_path,
};
use crate::item_layout::ItemLayout;
use crate::large_image::{
    LargeImageManager, decode_large_image, should_use_dedicated_worker, should_use_tiling,
};
use crate::localize::LANGUAGE_SORTER;
use crate::location::{EditLocation, Location, SearchLocation};
use crate::operation::{Controller, ControllerState, OperationError, SourceGuard};
pub use crate::scan::{
    SearchFilter, SearchKind, SearchModified, SearchPhase, SearchSource, SearchTraversal,
};
use crate::scan::{SearchRun, SearchUpdate};
pub use crate::search_match::SearchOrder;
use crate::search_match::{RankKey, SearchMatcher};
use crate::storage::{StorageRequest, StorageRequests};
use crate::thumbnail_cacher::PreviewRevision;
use crate::trash::TrashItemSize;
use crate::{FxOrderMap, fl, format_size, menu, mime_app, mouse_area};

const LIST_NAME_MIN_WIDTH: f32 = 300.0;
const LIST_MODIFIED_WIDTH: f32 = 200.0;
const LIST_SIZE_WIDTH: f32 = 100.0;
const LIST_FULL_MIN_WIDTH: f32 = LIST_NAME_MIN_WIDTH + LIST_MODIFIED_WIDTH + LIST_SIZE_WIDTH;

pub const DOUBLE_CLICK_DURATION: Duration = Duration::from_millis(500);
pub const HOVER_DURATION: Duration = Duration::from_millis(1600);
pub const TYPE_SELECT_TIMEOUT: Duration = Duration::from_millis(1000);
//TODO: configurable thumbnail size?
const MAX_DIRECTORY_CHILDREN: usize = 10_000;
const VISIBLE_CHILD_COUNT_JOBS: usize = 2;
pub const THUMBNAIL_SIZE: u32 = (ICON_SIZE_GRID as u32) * (ICON_SCALE_MAX as u32);

// Thumbnail generation semaphore - limits parallel thumbnail workers
// Uses 4 workers for balanced throughput and memory usage
pub(crate) static PREVIEW_WORKERS: LazyLock<usize> = LazyLock::new(|| num_cpus::get().clamp(1, 4));
pub static THUMB_SEMAPHORE: LazyLock<tokio::sync::Semaphore> =
    LazyLock::new(|| tokio::sync::Semaphore::const_new(*PREVIEW_WORKERS));

pub(crate) static SORT_OPTION_FALLBACK: LazyLock<FxHashMap<String, (HeadingOptions, bool)>> =
    LazyLock::new(|| {
        FxHashMap::from_iter(dirs::download_dir().into_iter().map(|mut dir| {
            dir.push("");
            (
                Location::Path(dir).to_string(),
                (HeadingOptions::Modified, false),
            )
        }))
    });

fn button_appearance(
    theme: &theme::Theme,
    selected: bool,
    highlighted: bool,
    cut: bool,
    focused: bool,
    accent: bool,
    condensed_radius: bool,
    desktop: bool,
) -> widget::button::Style {
    let cosmic = theme.cosmic();
    let mut appearance = widget::button::Style::new();
    if selected {
        if accent {
            appearance.background = Some(Color::from(cosmic.accent_color()).into());
            appearance.icon_color = Some(Color::from(cosmic.on_accent_color()));
            if cut {
                appearance.text_color = Some(Color::from(cosmic.accent.on_disabled));
            } else {
                appearance.text_color = Some(Color::from(cosmic.on_accent_color()));
            }
        } else {
            appearance.background = Some(Color::from(cosmic.bg_component_color()).into());
        }
    } else if highlighted {
        if accent {
            appearance.background = Some(Color::from(cosmic.bg_component_color()).into());
            appearance.icon_color = Some(Color::from(cosmic.on_bg_component_color()));
            appearance.text_color = Some(Color::from(cosmic.on_bg_component_color()));
            if cut {
                appearance.text_color = Some(Color::from(
                    cosmic.background(theme.transparent).component.on_disabled,
                ));
            } else {
                appearance.text_color = Some(Color::from(cosmic.on_bg_component_color()));
            }
        } else {
            appearance.background = Some(Color::from(cosmic.bg_component_color()).into());
        }
    } else if desktop {
        appearance.background = Some(Color::from(cosmic.bg_color()).into());
        appearance.icon_color = Some(Color::from(cosmic.on_bg_color()));
        if cut {
            appearance.text_color = Some(Color::from(
                cosmic.background(theme.transparent).component.disabled,
            ));
        } else {
            appearance.text_color = Some(Color::from(cosmic.on_bg_color()));
        }
    } else if cut {
        appearance.text_color = Some(Color::from(
            cosmic.background(theme.transparent).component.on_disabled,
        ));
    }
    if focused && accent {
        appearance.outline_width = 1.0;
        appearance.outline_color = Color::from(cosmic.accent_color());
        appearance.border_width = 2.0;
        appearance.border_color = Color::TRANSPARENT;
    }
    if condensed_radius {
        appearance.border_radius = cosmic.radius_xs().into();
    } else {
        appearance.border_radius = cosmic.radius_s().into();
    }
    appearance
}

fn button_style(
    selected: bool,
    highlighted: bool,
    cut: bool,
    accent: bool,
    condensed_radius: bool,
    desktop: bool,
) -> theme::Button {
    //TODO: move to libcosmic?
    theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            button_appearance(
                theme,
                selected,
                highlighted,
                cut,
                focused,
                accent,
                condensed_radius,
                desktop,
            )
        }),
        disabled: Box::new(move |theme| {
            button_appearance(
                theme,
                selected,
                highlighted,
                cut,
                false,
                accent,
                condensed_radius,
                desktop,
            )
        }),
        hovered: Box::new(move |focused, theme| {
            button_appearance(
                theme,
                selected,
                highlighted,
                cut,
                focused,
                accent,
                condensed_radius,
                desktop,
            )
        }),
        pressed: Box::new(move |focused, theme| {
            button_appearance(
                theme,
                selected,
                highlighted,
                cut,
                focused,
                accent,
                condensed_radius,
                desktop,
            )
        }),
    }
}

pub static MODE_NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
    vec![
        // Mode 0
        fl!("none"),
        // Mode 1
        fl!("execute-only"),
        // Mode 2
        fl!("write-only"),
        // Mode 3
        fl!("write-execute"),
        // Mode 4
        fl!("read-only"),
        // Mode 5
        fl!("read-execute"),
        // Mode 6
        fl!("read-write"),
        // Mode 7
        fl!("read-write-execute"),
    ]
});

pub const MODE_SHIFT_USER: u32 = 6;
pub const MODE_SHIFT_GROUP: u32 = 3;
pub const MODE_SHIFT_OTHER: u32 = 0;

pub const fn get_mode_part(mode: u32, shift: u32) -> u32 {
    (mode >> shift) & 0o7
}

pub fn set_mode_part(mode: u32, shift: u32, bits: u32) -> u32 {
    assert!(bits <= 0o7);
    (mode & !(0o7 << shift)) | (bits << shift)
}

//TODO: replace with Path::has_trailing_sep when stable
fn has_trailing_sep(path: &Path) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .last()
        .copied()
        .is_some_and(|b| path::is_separator(b as char))
}

fn tab_complete(path: &Path) -> Result<Vec<(String, PathBuf)>, Box<dyn Error>> {
    let parent = if has_trailing_sep(path) && path.is_dir() {
        // Show completions inside existing child directory instead of parent
        path
    } else {
        path.parent()
            .ok_or_else(|| format!("path has no parent {}", path.display()))?
    };

    let child_os = path.strip_prefix(parent)?;
    let child = child_os
        .to_str()
        .ok_or_else(|| format!("invalid UTF-8 {}", child_os.display()))?;

    let pattern = format!("^{}", regex::escape(child));
    let regex = regex::RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()?;

    let mut completions = Vec::new();
    for entry_res in fs::read_dir(parent)? {
        let entry = entry_res?;
        let file_name_os = entry.file_name();
        let Some(file_name) = file_name_os.to_str() else {
            continue;
        };
        // Don't list hidden files before entering a pattern
        if pattern == "^" && file_name.starts_with('.') {
            continue;
        }
        if regex.is_match(file_name) {
            completions.push((file_name.to_string(), entry.path()));
        }
    }

    completions.sort_by(|a, b| LANGUAGE_SORTER.compare(&a.0, &b.0));
    //TODO: make the list scrollable?
    completions.truncate(8);
    Ok(completions)
}

#[cfg(feature = "desktop")]
pub fn parse_desktop_file(path: &Path) -> (Option<String>, Option<String>) {
    let locales = get_languages_from_env();
    let entry = match DesktopEntry::from_path(path, Some(&locales)) {
        Ok(ok) => ok,
        Err(err) => {
            log::warn!("failed to parse {}: {}", path.display(), err);
            return (None, None);
        }
    };
    (
        entry.name(&locales).map(|s| s.into_owned()),
        entry.icon().map(str::to_string),
    )
}

pub struct TaskWrapper(pub cosmic::Task<Message>);

impl From<cosmic::Task<Message>> for TaskWrapper {
    fn from(task: cosmic::Task<Message>) -> Self {
        Self(task)
    }
}

impl fmt::Debug for TaskWrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskWrapper").finish()
    }
}

#[derive(Debug)]
pub enum Command {
    Action(Action),
    Surface(cosmic::surface::Action<Message>),
    AddNetworkDrive,
    AddToSidebar(PathBuf),
    AutoScroll(Option<f32>),
    ChangeLocation(String, Location, Option<Vec<PathBuf>>),
    Delete(Vec<PathBuf>),
    DropFiles(PathBuf, ClipboardPaste),
    ClearRecents,
    EmptyTrash,
    #[cfg(feature = "desktop")]
    ExecEntryAction(cosmic::desktop::DesktopEntryData, usize),
    Iced(TaskWrapper),
    OpenFile(Vec<PathBuf>),
    OpenInNewTab(PathBuf),
    OpenInNewWindow(PathBuf),
    OpenTrash,
    Preview(PreviewKind),
    RunContextAction(usize),
    SetOpenWith(Mime, String),
    SetPermissions(PathBuf, u32),
    SetMultiplePermissions(Vec<(PathBuf, u32)>),
    SetSort(String, HeadingOptions, bool),
    WindowDrag,
    WindowToggleMaximize,
}

#[derive(Clone, Debug)]
pub enum Message {
    AddNetworkDrive,
    AutoScroll(Option<f32>),
    Click(Option<usize>),
    DoubleClick(Option<usize>),
    ClickRelease(Option<usize>),
    Config(TabConfig),
    ContextAction(Action),
    RightClickBackground,
    Surface(cosmic::surface::Action<Message>),
    LocationContextMenuIndex(Option<usize>),
    LocationMenuAction(LocationMenuAction),
    Drag(Option<Rectangle>),
    DragEnd,
    EditLocation(Option<EditLocation>),
    EditLocationComplete(usize),
    EditLocationEnable,
    EditLocationSubmit,
    EditLocationTab,
    OpenInNewTab(PathBuf),
    ClearRecents,
    EmptyTrash,
    #[cfg(feature = "desktop")]
    ExecEntryAction(Option<PathBuf>, usize),
    Gallery(bool),
    GalleryPrevious,
    GalleryNext,
    GalleryToggle,
    FolderFilterActivate,
    FolderFilterInput(String),
    FolderFilterClear,
    GoNext,
    GoPrevious,
    ItemDown,
    ItemLeft,
    ItemPageDown,
    ItemPageUp,
    ItemRight,
    ItemUp,
    Location(Location),
    LocationUp,
    StorageLocationResolved(u64, Option<NavigationOutcome>, Option<usize>),
    StorageMetadata(u64, Vec<(PathBuf, fs::Metadata)>),
    Open(Option<PathBuf>),
    Reload,
    RightClick(Option<Point>, Option<usize>),
    MiddleClick(usize),
    Resize(Rectangle),
    Scroll(Viewport),
    ScrollTab(f32),
    ScrollToFocused,
    RestoreScrollAnchor,
    PreviewViewportReady,
    SearchResults(Arc<SearchUpdate>),
    SearchRow(Arc<SearchRowKey>, SearchRowInteraction),
    SearchSubmit,
    SearchOptions(bool),
    SearchDirectRetry,
    SearchStop,
    SearchSort(SearchOrder),
    SearchFilter(SearchFilter),
    SearchTraversal(SearchTraversal),
    SearchMore,
    SelectAll,
    SelectFirst,
    SelectLast,
    SetOpenWith(Mime, String),
    RunContextAction(usize),
    SetPermissions(PathBuf, u32),
    ShiftPermissions(Option<(PathBuf, u32)>, u32, u32),
    SetSort(HeadingOptions, bool),
    TabComplete(PathBuf, Vec<(String, PathBuf)>),
    Thumbnail(widget::Id, PathBuf, Option<PreviewRevision>, ItemThumbnail),
    ToggleSort(HeadingOptions),
    Drop(Option<(Location, ClipboardPaste)>),
    DndHover(Location),
    DndEnter(Location),
    DndLeave(Location),
    WindowDrag,
    WindowToggleMaximize,
    ZoomIn,
    ZoomOut,
    HighlightDeactivate(usize),
    HighlightActivate(usize),
    DirectorySize(PathBuf, DirSize),
    DirectoryChildren(widget::Id, PathBuf, Option<usize>),
    Checksums(PathBuf, ChecksumState),
    CalculateChecksums(PathBuf),
    CopyChecksum(String),
    ImageDecoded(PathBuf, u32, u32, Vec<u8>, Option<(u32, u32)>, u64),
    ImageDecodeFailed(PathBuf, u64), // path, width, height, pixels, display_size, generation
}

#[derive(Clone, Debug)]
pub enum NavigationOutcome {
    Browse(Location, Option<PathBuf>),
    Open(PathBuf),
}

fn resolve_navigation(
    location: Location,
    open_file: bool,
    desktop: bool,
) -> Option<NavigationOutcome> {
    let (mut target, is_dir) = location.normalize_with_kind();
    if open_file
        && is_dir == Some(false)
        && let Location::Path(path) = location
    {
        return Some(NavigationOutcome::Open(path));
    }
    if desktop && let Location::Path(path) = target {
        return Some(NavigationOutcome::Open(path));
    }
    let mut selection = None;
    if is_dir == Some(false)
        && let Some(path) = target.path_opt()
    {
        let parent = path.parent()?;
        if !parent.is_dir() {
            return None;
        }
        selection = Some(path.clone());
        target = target.with_path(parent.to_path_buf());
    }
    Some(NavigationOutcome::Browse(target, selection))
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LocationMenuAction {
    OpenInNewTab(usize),
    OpenInNewWindow(usize),
    Preview(usize),
    AddToSidebar(usize),
}

impl MenuAction for LocationMenuAction {
    type Message = Message;

    fn message(&self) -> Self::Message {
        Message::LocationMenuAction(*self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum View {
    Grid,
    List,
}
#[derive(Clone, Copy, Debug, Hash, PartialEq, PartialOrd, Ord, Eq, Deserialize, Serialize)]
pub enum HeadingOptions {
    Name = 0,
    Modified,
    Size,
    TrashedOn,
}

impl fmt::Display for HeadingOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name => write!(f, "{}", fl!("name")),
            Self::Modified => write!(f, "{}", fl!("modified")),
            Self::Size => write!(f, "{}", fl!("size")),
            Self::TrashedOn => write!(f, "{}", fl!("trashed-on")),
        }
    }
}

impl HeadingOptions {
    pub fn names() -> Vec<String> {
        vec![
            Self::Name.to_string(),
            Self::Modified.to_string(),
            Self::Size.to_string(),
            Self::TrashedOn.to_string(),
        ]
    }
}

#[derive(Clone, Debug)]
pub enum Mode {
    App,
    Desktop,
    Dialog(DialogKind),
}

impl Mode {
    /// Whether multiple files can be selected in this mode
    pub fn multiple(&self) -> bool {
        match self {
            Self::App | Self::Desktop => true,
            Self::Dialog(dialog) => dialog.multiple(),
        }
    }
}

pub struct SearchRowKey {
    generation: u64,
    path: PathBuf,
}

impl fmt::Debug for SearchRowKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchRowKey")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SearchRowInteraction {
    Click,
    DoubleClick,
    Release,
    MiddleClick,
    RightClick(Option<Point>),
    Highlight,
    Unhighlight,
}

impl SearchRowInteraction {
    fn message(self, index: usize) -> Message {
        match self {
            Self::Click => Message::Click(Some(index)),
            Self::DoubleClick => Message::DoubleClick(Some(index)),
            Self::Release => Message::ClickRelease(Some(index)),
            Self::MiddleClick => Message::MiddleClick(index),
            Self::RightClick(point) => Message::RightClick(point, Some(index)),
            Self::Highlight => Message::HighlightActivate(index),
            Self::Unhighlight => Message::HighlightDeactivate(index),
        }
    }

    fn target(self, key: Option<&Arc<SearchRowKey>>, index: usize) -> Message {
        match key {
            Some(key) => Message::SearchRow(key.clone(), self),
            None => self.message(index),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SearchStatus {
    pub phase: SearchPhase,
    pub source: SearchSource,
    pub matched: usize,
    pub excluded_mounts: usize,
    pub shown: usize,
    pub has_more: bool,
    pub order: SearchOrder,
    pub filter: SearchFilter,
    pub traversal: SearchTraversal,
    pub page: usize,
}

struct FolderFilter {
    query: String,
    matching: Option<FxHashSet<widget::Id>>,
    original_anchor: Option<ScrollAnchor>,
}

impl FolderFilter {
    fn matches(&self, item: &Item) -> bool {
        self.matching
            .as_ref()
            .is_none_or(|matching| matching.contains(&item.state.button_id))
    }

    fn apply(&mut self, items: &mut [Item], show_hidden: bool) {
        let matcher = SearchMatcher::new(&self.query);
        self.matching = (!matcher.is_empty()).then(|| {
            items
                .iter()
                .filter(|item| {
                    let name = item
                        .path_opt()
                        .and_then(|path| path.file_name())
                        .unwrap_or_else(|| std::ffi::OsStr::new(&item.name));
                    matcher.match_name(name).is_some()
                })
                .map(|item| item.state.button_id.clone())
                .collect()
        });
        self.clear_filtered_selection(items, show_hidden);
    }

    fn clear_filtered_selection(&self, items: &mut [Item], show_hidden: bool) {
        for item in items {
            if !self.matches(item) || (!show_hidden && item.hidden) {
                item.state.selected = false;
                item.state.overlaps_drag_rect = false;
                item.state.pos_opt.set(None);
                item.state.rect_opt.set(None);
            }
        }
    }
}

struct SearchState {
    run: SearchRun,
    phase: SearchPhase,
    root_unavailable: bool,
    source: SearchSource,
    matched: usize,
    excluded_mounts: usize,
    has_more: bool,
    page: usize,
    rows: Vec<RankKey>,
    restore_selection: BTreeSet<PathBuf>,
    options_open: bool,
}

struct SearchOrigin {
    location: Location,
    selection: Vec<PathBuf>,
    focus: Option<SearchReturnFocus>,
}

enum SearchReturnFocus {
    Item(SourceGuard),
    Widget(widget::Id),
}

pub(crate) fn capture_search_focus() -> cosmic::iced::Task<Option<widget::Id>> {
    use cosmic::iced::core::widget::operation::{Operation, Outcome, focusable::Focusable};

    struct CaptureFocus(Option<widget::Id>);

    impl Operation<Option<widget::Id>> for CaptureFocus {
        fn focusable(&mut self, id: Option<&widget::Id>, _: Rectangle, state: &mut dyn Focusable) {
            if state.is_focused() && id.is_some() {
                self.0 = id.cloned();
            }
        }

        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<widget::Id>>)) {
            operate(self);
        }

        fn finish(&self) -> Outcome<Option<widget::Id>> {
            Outcome::Some(self.0.clone())
        }
    }

    cosmic::iced::runtime::task::widget(CaptureFocus(None))
}

impl SearchState {
    fn new(location: &Location, sizes: IconSizes, order: SearchOrder) -> Option<Self> {
        let Location::Search(scope, term, hidden, _) = location else {
            return None;
        };
        let phase = if term.trim().is_empty() {
            SearchPhase::Idle
        } else {
            SearchPhase::Scanning
        };
        Some(Self {
            run: SearchRun::new(scope.clone(), term.clone(), *hidden, sizes, order),
            phase,
            root_unavailable: false,
            source: SearchSource::Direct,
            matched: 0,
            excluded_mounts: 0,
            has_more: false,
            page: 1,
            rows: Vec::new(),
            restore_selection: BTreeSet::new(),
            options_open: false,
        })
    }

    fn accepts(&self, update: &SearchUpdate) -> bool {
        self.phase == SearchPhase::Scanning && self.run.generation == update.generation
    }
}

impl Drop for SearchState {
    fn drop(&mut self) {
        self.run.cancel();
    }
}

// TODO when creating items, pass <Arc<SelectedItems>> to each item
// as a drag data, so that when dnd is initiated, they are all included
type ColumnSort = (HeadingOptions, bool, bool);

struct SortedItems {
    sort: ColumnSort,
    indices: Arc<[usize]>,
}

struct VisibleItems {
    sorted: Arc<[usize]>,
    show_hidden: bool,
    indices: Arc<[usize]>,
}

struct PlacedItems {
    order: Arc<[usize]>,
    layout: ItemLayout,
}

struct ListingUpdateTrace {
    action: &'static str,
    items: usize,
    started: Instant,
}

impl ListingUpdateTrace {
    fn start(message: &Message, modifiers: Modifiers, items: usize) -> Option<Self> {
        if !log::log_enabled!(target: "cosmic_files::listing", log::Level::Trace) {
            return None;
        }
        let action = match message {
            Message::Click(_) if modifiers.contains(Modifiers::SHIFT) => "shift-click",
            Message::Click(_) => "click",
            Message::ClickRelease(_) => "release",
            Message::Scroll(_) => "scroll",
            Message::Resize(_) => "resize",
            Message::Drag(_) => "drag-rectangle",
            Message::DragEnd => "drag-end",
            Message::Drop(_) => "drop",
            Message::ContextAction(Action::Rename) => "rename",
            Message::StorageMetadata(..) => "metadata-refresh",
            _ => return None,
        };
        Some(Self {
            action,
            items,
            started: Instant::now(),
        })
    }
}

impl Drop for ListingUpdateTrace {
    fn drop(&mut self) {
        log::trace!(target: "cosmic_files::listing", "listing phase=handler action={} items={} elapsed_us={}",
            self.action, self.items, self.started.elapsed().as_micros());
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScrollAnchor {
    item: SourceGuard,
    offset_in_row: f32,
}

pub struct Tab {
    //TODO: make more items private
    pub location: Location,
    pub location_ancestors: Vec<(Location, String)>,
    pub location_title: String,
    pub(crate) storage_scans: StorageRequests,
    pub(crate) storage_error: Option<std::io::ErrorKind>,
    pub(crate) directory_identity: Option<crate::storage::DirectoryIdentity>,
    storage_navigation: StorageRequests,
    storage_metadata: StorageRequests,
    pending_metadata: BTreeSet<PathBuf>,
    /// Breadcrumb whose context menu is open, drawn as active while it shows
    pub location_context_menu_index: Option<usize>,
    pub mode: Mode,
    pub scroll_opt: Option<AbsoluteOffset>,
    pending_scroll_anchor: Option<ScrollAnchor>,
    pub size_opt: Cell<Option<Size>>,
    pub content_height_opt: Cell<Option<f32>>,
    pub viewport_opt: Option<Rectangle>,
    pub item_view_size_opt: Cell<Option<Size>>,
    pub edit_location: Option<EditLocation>,
    pub edit_location_id: widget::Id,
    pub history_i: usize,
    pub history: Vec<Location>,
    pub config: TabConfig,
    pub thumb_config: ThumbCfg,
    pub sort_name: HeadingOptions,
    pub sort_direction: bool,
    pub(crate) reopened_sort_location: Option<Location>,
    pub(crate) saved_search_id: Option<crate::saved_search::SavedSearchId>,
    pub gallery: bool,
    pub(crate) parent_item_opt: Option<Box<Item>>,
    pub(crate) items_opt: Option<Vec<Item>>,
    sorted_items: RefCell<Option<SortedItems>>,
    visible_items: RefCell<Option<VisibleItems>>,
    placed_items: RefCell<Option<PlacedItems>>,
    preview_layout_revision: Cell<u64>,
    pub dnd_hovered: Option<(Location, Instant)>,
    pub(crate) scrollable_id: widget::Id,
    widget_namespace: u64,
    select_focus: Option<usize>,
    select_range: Option<(usize, usize)>,
    clicked: Option<usize>,
    // Keep the validated selection available to a press and early motion that
    // arrive in one widget event batch, before the app can rebuild the view.
    drag_paths: Option<Arc<[PathBuf]>>,
    drag_pressed_row: Option<usize>,
    drag_listing_generation: u64,
    last_right_click: Option<usize>,
    search: Option<SearchState>,
    #[cfg(feature = "a11y")]
    search_status_id: widget::Id,
    #[cfg(feature = "a11y")]
    search_controls_id: widget::Id,
    search_choice_ids: [widget::Id; 4],
    search_options_id: widget::Id,
    #[cfg(feature = "a11y")]
    file_pane_id: widget::Id,
    #[cfg(feature = "a11y")]
    column_heading_ids: [widget::Id; 4],
    pub(crate) dialog_item_filter: Option<Arc<DialogItemFilter>>,
    folder_filter: Option<FolderFilter>,
    folder_filter_id: widget::Id,
    search_origin: Option<SearchOrigin>,
    search_return_focus: Option<SearchReturnFocus>,
    date_time_formatter: DateTimeFormatter<fieldsets::YMDT>,
    time_formatter: DateTimeFormatter<fieldsets::T>,
    window_id: Option<window::Id>,
    large_image_manager: LargeImageManager,
    gallery_requests: StorageRequests,
    gallery_source: Option<(PathBuf, PreviewRevision)>,
    gallery_close_id: widget::Id,
    #[cfg(feature = "a11y")]
    gallery_status_id: widget::Id,
}

fn count_directory_children(path: &Path, limit: usize) -> std::io::Result<Option<usize>> {
    let mut count = 0;
    for entry in fs::read_dir(path)?.take(limit + 1) {
        entry?;
        count += 1;
    }
    Ok((count <= limit).then_some(count))
}

fn needs_child_count(item: &Item) -> bool {
    if item.state.directory_count_attempted || !item.state.allow_automatic_preview {
        return false;
    }
    match &item.metadata {
        ItemMetadata::Path {
            metadata,
            children_opt: None,
            ..
        } => metadata.is_dir(),
        #[cfg(feature = "gvfs")]
        ItemMetadata::GvfsPath {
            is_dir: true,
            children_opt: None,
            ..
        } => true,
        _ => false,
    }
}

fn calculate_dir_size(
    path: &Path,
    controller: &Controller,
    request: &StorageRequest,
) -> Result<u64, OperationError> {
    let mut total = 0;
    for entry_res in WalkDir::new(path) {
        let state = if request.is_canceled() {
            ControllerState::Cancelled
        } else {
            controller.state()
        };
        if state != ControllerState::Running {
            return Err(OperationError::from_state(state, controller));
        }
        if let Ok(entry) = entry_res
            && let Ok(metadata) = entry.metadata()
            && metadata.is_file()
        {
            total += metadata.len();
        }
    }
    Ok(total)
}

/// Calculate file checksums in a single pass over the file. To add another
/// digest, hash it alongside `sha256_hasher` in the loop below and add a field
/// to [`FileChecksums`]; the file is only read once.
async fn calculate_checksums(path: &Path) -> Result<FileChecksums, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut file = File::open(&path).map_err(|e| e.to_string())?;
        let mut sha256_hasher = Sha256::new();

        let mut buffer = [0u8; 8192];
        loop {
            let bytes_read = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if bytes_read == 0 {
                break;
            }
            sha256_hasher.update(&buffer[..bytes_read]);
        }

        Ok(FileChecksums {
            sha256: sha256_hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

impl Tab {
    pub fn new(
        location: Location,
        config: TabConfig,
        thumb_config: ThumbCfg,
        sorting_options: Option<&FxOrderMap<String, (HeadingOptions, bool)>>,
        scrollable_id: widget::Id,
        window_id: Option<window::Id>,
    ) -> Self {
        static NEXT_WIDGET_NAMESPACE: AtomicU64 = AtomicU64::new(1);
        let location_str = location.to_string();
        let (sort_name, sort_direction) = sorting_options
            .and_then(|opts| opts.get(&location_str))
            .or_else(|| SORT_OPTION_FALLBACK.get(&location_str))
            .copied()
            .unwrap_or((HeadingOptions::Name, true));
        let location = location.normalize_uri();
        let location_ancestors = location.ancestors();
        let location_title = location.title();
        let history = vec![location.clone()];
        let search = SearchState::new(&location, config.icon_sizes, SearchOrder::Relevance);
        let items_opt = search.as_ref().map(|_| Vec::new());
        Self {
            location,
            location_ancestors,
            location_title,
            storage_scans: StorageRequests::default(),
            storage_error: None,
            directory_identity: None,
            storage_navigation: StorageRequests::default(),
            storage_metadata: StorageRequests::default(),
            pending_metadata: BTreeSet::new(),
            location_context_menu_index: None,
            mode: Mode::App,
            scroll_opt: None,
            pending_scroll_anchor: None,
            size_opt: Cell::new(None),
            content_height_opt: Cell::new(None),
            viewport_opt: None,
            item_view_size_opt: Cell::new(None),
            edit_location: None,
            edit_location_id: widget::Id::unique(),
            history_i: 0,
            history,
            config,
            thumb_config,
            sort_name,
            sort_direction,
            reopened_sort_location: None,
            saved_search_id: None,
            gallery: false,
            parent_item_opt: None,
            items_opt,
            sorted_items: RefCell::new(None),
            visible_items: RefCell::new(None),
            placed_items: RefCell::new(None),
            preview_layout_revision: Cell::new(0),
            scrollable_id,
            widget_namespace: NEXT_WIDGET_NAMESPACE.fetch_add(1, AtomicOrdering::Relaxed),
            select_focus: None,
            select_range: None,
            clicked: None,
            dnd_hovered: None,
            drag_paths: None,
            drag_pressed_row: None,
            drag_listing_generation: 0,
            last_right_click: None,
            search,
            #[cfg(feature = "a11y")]
            search_status_id: widget::Id::unique(),
            #[cfg(feature = "a11y")]
            search_controls_id: widget::Id::unique(),
            search_choice_ids: std::array::from_fn(|_| widget::Id::unique()),
            search_options_id: widget::Id::unique(),
            #[cfg(feature = "a11y")]
            file_pane_id: widget::Id::unique(),
            #[cfg(feature = "a11y")]
            column_heading_ids: std::array::from_fn(|_| widget::Id::unique()),
            dialog_item_filter: None,
            folder_filter: None,
            folder_filter_id: widget::Id::unique(),
            search_origin: None,
            search_return_focus: None,
            date_time_formatter: date_time_formatter(config.military_time),
            time_formatter: time_formatter(config.military_time),
            window_id,
            large_image_manager: LargeImageManager::new(),
            gallery_requests: StorageRequests::default(),
            gallery_source: None,
            gallery_close_id: widget::Id::unique(),
            #[cfg(feature = "a11y")]
            gallery_status_id: widget::Id::unique(),
        }
    }

    pub fn title(&self) -> String {
        //TODO: is it possible to return a &str?
        self.location_title.clone()
    }

    pub const fn items_opt(&self) -> Option<&Vec<Item>> {
        self.items_opt.as_ref()
    }

    pub fn items_opt_mut(&mut self) -> Option<&mut Vec<Item>> {
        self.invalidate_listing_order();
        self.items_opt.as_mut()
    }

    pub(crate) fn invalidate_visible_order(&mut self) {
        self.drag_paths = None;
        self.drag_pressed_row = None;
        self.drag_listing_generation = self.drag_listing_generation.wrapping_add(1);
        self.visible_items.get_mut().take();
        self.placed_items.get_mut().take();
    }

    fn invalidate_listing_order(&mut self) {
        self.sorted_items.get_mut().take();
        self.invalidate_visible_order();
    }

    pub fn set_items(&mut self, mut items: Vec<Item>) {
        self.invalidate_listing_order();
        let previous = self.items_opt.as_deref().unwrap_or_default();
        let location_at = |index| {
            previous
                .get(index)
                .and_then(|item: &Item| item.location_opt.as_ref())
        };
        let focused_location = self.select_focus.and_then(location_at);
        let clicked_location = self.clicked.and_then(location_at);
        let context_location = self.last_right_click.and_then(location_at);
        let range_locations = self
            .select_range
            .and_then(|(first, last)| location_at(first).zip(location_at(last)));
        let highlighted = previous
            .iter()
            .find(|item| item.state.highlighted)
            .and_then(|item| item.location_opt.as_ref());
        let selected: FxHashMap<_, _> = self
            .selected_items()
            .filter_map(|item| {
                let location = item.location_opt.as_ref()?;
                let identity = location
                    .path_opt()
                    .zip(item.metadata.path_entry_metadata())
                    .map(|(path, metadata)| SourceGuard::new(path.clone(), metadata));
                Some((location, identity))
            })
            .collect();
        let mut focused = None;
        let mut clicked = None;
        let mut context = None;
        let mut range_first = None;
        let mut range_last = None;
        for (index, item) in items.iter_mut().enumerate() {
            let location = item.location_opt.as_ref();
            let previous_selection = location.and_then(|location| selected.get(location));
            let replaced_selection = previous_selection
                .and_then(Option::as_ref)
                .zip(item.metadata.path_entry_metadata())
                .is_some_and(|(identity, metadata)| !identity.matches_metadata(metadata));
            item.state.selected = previous_selection.is_some() && !replaced_selection;
            item.state.highlighted = location.is_some() && location == highlighted;
            if location.is_some() {
                if location == focused_location {
                    focused = Some(index);
                }
                if location == clicked_location {
                    clicked = Some(index);
                }
                if location == context_location {
                    context = Some(index);
                }
            }
            if !replaced_selection && let Some((first, last)) = range_locations {
                if location == Some(first) {
                    range_first = Some(index);
                }
                if location == Some(last) {
                    range_last = Some(index);
                }
            }
        }
        if let Some(filter) = &mut self.folder_filter {
            filter.apply(&mut items, self.config.show_hidden);
            let visible = |index: usize| {
                Self::filter_allows_item(Some(filter), &items[index], self.config.show_hidden)
            };
            focused = focused.filter(|&index| visible(index));
            range_first = range_first.filter(|&index| visible(index));
            range_last = range_last.filter(|&index| visible(index));
        }
        self.select_focus = focused;
        self.clicked = clicked;
        self.last_right_click = context;
        self.select_range = range_first.zip(range_last);
        self.items_opt = Some(items);
    }

    pub fn cut_selected(&mut self) {
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                item.state.cut = item.state.selected;
            }
        }
    }

    pub fn refresh_cut(&mut self, locations: &[PathBuf]) {
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                item.state.cut = false;
                if let Some(location_path) = item.location_opt.as_ref().and_then(Location::path_opt)
                    && locations.contains(location_path)
                {
                    item.state.cut = true;
                }
            }
        }
    }

    pub(crate) fn selected_local_parent(&self) -> Option<&Path> {
        let mut selected = self.selected_items();
        let item = selected.next()?;
        if selected.next().is_some() {
            return None;
        }
        match &item.location_opt {
            Some(Location::Path(path)) => path.parent(),
            _ => None,
        }
    }

    pub fn selected_locations(&self) -> Vec<Location> {
        self.selected_items()
            .filter_map(|item| item.location_opt.clone())
            .collect()
    }

    pub(crate) fn selected_items(&self) -> impl Iterator<Item = &Item> {
        self.items_opt.iter().flatten().filter(|item| {
            item.state.selected
                && Self::filter_allows_item(
                    self.folder_filter.as_ref(),
                    item,
                    self.config.show_hidden,
                )
        })
    }

    fn capture_drag_paths(&mut self, single_index: Option<usize>) {
        let paths: Arc<[PathBuf]> = if let Some(index) = single_index {
            self.items_opt
                .as_ref()
                .and_then(|items| items.get(index))
                .filter(|item| item.state.selected)
                .and_then(Item::path_opt)
                .cloned()
                .into_iter()
                .collect()
        } else {
            self.selected_items()
                .filter_map(|item| item.path_opt().cloned())
                .collect()
        };
        self.drag_paths = (!paths.is_empty()).then_some(paths);
    }

    fn drag_paths_for_press(&self, index: usize, modifiers: Modifiers) -> Option<Arc<[PathBuf]>> {
        let item = self.items_opt.as_ref()?.get(index)?;
        if !self.filter_allows_index(index)
            || (!item.metadata.is_dir()
                && matches!(&self.mode, Mode::Dialog(dialog) if dialog.is_dir()))
        {
            return None;
        }
        if self.drag_pressed_row == Some(index) {
            return self.drag_paths.clone();
        }

        // A press and motion can arrive before the selection message is applied.
        // Defer modifier gestures until the app has applied the actual range or toggle.
        if self.mode.multiple() && modifiers.intersects(Modifiers::CTRL | Modifiers::SHIFT) {
            return None;
        }
        if item.state.selected {
            Some(self.drag_paths.clone().unwrap_or_else(|| {
                self.selected_items()
                    .filter_map(|item| item.path_opt().cloned())
                    .collect()
            }))
        } else {
            Some(Arc::from([item.path_opt()?.clone()]))
        }
    }

    pub fn select_all(&mut self) {
        self.drag_paths = None;
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                item.state.selected = (self.config.show_hidden || !item.hidden)
                    && self
                        .folder_filter
                        .as_ref()
                        .is_none_or(|filter| filter.matches(item));
            }
        }
    }

    pub fn select_none(&mut self) -> bool {
        self.drag_paths = None;
        self.select_focus = None;
        let mut had_selection = false;
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                if item.state.selected {
                    item.state.selected = false;
                    had_selection = true;
                }
            }
        }
        had_selection
    }

    pub fn select_name(&mut self, name: &str) {
        self.drag_paths = None;
        self.select_focus = None;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                item.state.selected = item.name == name
                    && Self::filter_allows_item(
                        self.folder_filter.as_ref(),
                        item,
                        self.config.show_hidden,
                    );
                if item.state.selected {
                    self.select_focus = Some(i);
                }
            }
        }
    }

    /// Selects the first item whose name starts with the given prefix (case-insensitive).
    /// Returns true if an item was selected.
    pub fn select_by_prefix(&mut self, prefix: &str) -> bool {
        self.drag_paths = None;
        let prefix_lower = prefix.to_lowercase();
        let focus = self.select_focus.take();

        if let Some(ref mut items) = self.items_opt {
            // First, deselect all items
            for item in items.iter_mut() {
                item.state.selected = false;
            }

            // Determine the start index of the search. When the index is before the currently focused item, it will be
            // considered first, otherwise last. Consider the focused item last when only a single character has been
            // typed, so we eagerly switch focus on the first character and stay on the same item as long as the prefix
            // matches.
            let single_char = prefix_lower.chars().count() == 1;
            let start = if single_char {
                Self::index_after_focus(focus, self.sort_direction)
            } else {
                Self::index_before_focus(focus, self.sort_direction)
            };
            self.select_focus = Self::select_first_prefix_from_index(
                &prefix_lower,
                items,
                start,
                self.sort_direction,
                self.folder_filter.as_ref(),
                self.config.show_hidden,
            );

            if self.select_focus.is_some() || single_char {
                return self.select_focus.is_some();
            }

            let mut chars = prefix_lower.chars();
            let Some(first) = chars.next() else {
                log::error!("search term is empty");
                return self.select_focus.is_some();
            };

            // Check if all entered characters are the same
            if !chars.all(|c| c == first) {
                return self.select_focus.is_some();
            }

            // Search for a single character when all entered characters are the same.
            // This allows cycling through items starting with the same character by repeatedly pressing a key.
            let start = Self::index_after_focus(focus, self.sort_direction);
            self.select_focus = Self::select_first_prefix_from_index(
                &first.to_string(),
                items,
                start,
                self.sort_direction,
                self.folder_filter.as_ref(),
                self.config.show_hidden,
            );

            return self.select_focus.is_some();
        }
        false
    }

    fn index_before_focus(current_focus: Option<usize>, forward: bool) -> usize {
        current_focus.map_or(0, |i| if forward { i } else { i + 1 })
    }

    fn index_after_focus(current_focus: Option<usize>, forward: bool) -> usize {
        current_focus.map_or(0, |i| if forward { i + 1 } else { i })
    }

    fn select_first_prefix_from_index(
        prefix_lower: &str,
        items: &mut [Item],
        start: usize,
        forward: bool,
        folder_filter: Option<&FolderFilter>,
        show_hidden: bool,
    ) -> Option<usize> {
        // Order the search item so they begin at `start`.
        let Some((until, after)) = items.split_at_mut_checked(start) else {
            log::error!(
                "invalid start index {start} for items of length {}",
                items.len()
            );
            return None;
        };
        let search_items = after
            .iter_mut()
            .enumerate()
            .map(|(i, item)| (i + start, item))
            .chain(until.iter_mut().enumerate())
            .filter(|(_, item)| Self::filter_allows_item(folder_filter, item, show_hidden));

        if forward {
            Self::select_first_prefix_match(prefix_lower, search_items)
        } else {
            Self::select_first_prefix_match(prefix_lower, search_items.rev())
        }
    }

    /// Selects the first item in the given iterator whose name starts with the given prefix.
    ///
    /// The `prefix` must be lowercase.
    fn select_first_prefix_match<'a>(
        prefix: &str,
        items: impl Iterator<Item = (usize, &'a mut Item)>,
    ) -> Option<usize> {
        for (i, item) in items {
            if item.name.to_lowercase().starts_with(prefix) {
                item.state.selected = true;
                return Some(i);
            }
        }
        None
    }

    pub fn select_paths(&mut self, paths: Vec<PathBuf>) {
        self.drag_paths = None;
        self.select_focus = None;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                item.state.selected = false;
                if let Some(path) = item.path_opt()
                    && paths.contains(path)
                    && Self::filter_allows_item(
                        self.folder_filter.as_ref(),
                        item,
                        self.config.show_hidden,
                    )
                {
                    item.state.selected = true;
                    self.select_focus = Some(i);
                }
            }
        }
    }

    fn select_position(&mut self, row: usize, col: usize, mod_shift: bool) -> bool {
        self.drag_paths = None;
        let mut start = (row, col);
        let mut end = (row, col);
        if mod_shift {
            if self.select_focus.is_none() || self.select_range.is_none() {
                // Set select range to initial state if necessary
                self.select_range = self.select_focus.map(|i| (i, i));
            }

            if let Some(pos) = self.select_range_start_pos_opt() {
                if pos.0 < row || (pos.0 == row && pos.1 < col) {
                    start = pos;
                } else {
                    end = pos;
                }
            }
        }

        let mut found = false;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                item.state.selected = false;
                if !Self::filter_allows_item(
                    self.folder_filter.as_ref(),
                    item,
                    self.config.show_hidden,
                ) {
                    continue;
                }
                let pos = match item.state.pos_opt.get() {
                    Some(some) => some,
                    None => continue,
                };
                if pos.0 < start.0 || (pos.0 == start.0 && pos.1 < start.1) {
                    // Before start
                    continue;
                }
                if pos.0 > end.0 || (pos.0 == end.0 && pos.1 > end.1) {
                    // After end
                    continue;
                }
                if pos == (row, col) {
                    // Update focus if this is what we wanted to select
                    self.select_focus = Some(i);
                    self.select_range = if mod_shift {
                        self.select_range.map(|r| (r.0, i))
                    } else {
                        Some((i, i))
                    };
                    found = true;
                }
                item.state.selected = true;
            }
        }
        found
    }

    pub fn select_rect(&mut self, rect: Rectangle, mod_ctrl: bool, mod_shift: bool) {
        self.drag_paths = None;
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                if !Self::filter_allows_item(
                    self.folder_filter.as_ref(),
                    item,
                    self.config.show_hidden,
                ) {
                    continue;
                }
                let was_overlapped = item.state.overlaps_drag_rect;
                item.state.overlaps_drag_rect = item
                    .state
                    .rect_opt
                    .get()
                    .is_some_and(|r| r.intersects(&rect));

                item.state.selected = if mod_ctrl || mod_shift {
                    if was_overlapped == item.state.overlaps_drag_rect {
                        item.state.selected
                    } else {
                        !item.state.selected
                    }
                } else {
                    item.state.overlaps_drag_rect
                };
            }
        }
    }

    pub fn select_focus_id(&self) -> Option<widget::Id> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_focus?)?;
        Some(item.state.button_id.clone())
    }

    fn select_focus_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_focus?)?;
        item.state.pos_opt.get()
    }

    fn dehighlight_all(&mut self) {
        if let Some(items) = self.items_opt.as_mut() {
            for item in items.iter_mut() {
                item.state.highlighted = false;
            }
        }
    }

    pub(crate) fn select_focus_scroll(&mut self) -> Option<AbsoluteOffset> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_focus?)?;
        let rect = item.state.rect_opt.get()?;

        //TODO: move to function
        let visible_rect = {
            let point = match self.scroll_opt {
                Some(offset) => Point::new(0.0, offset.y),
                None => Point::new(0.0, 0.0),
            };
            let size = self
                .item_view_size_opt
                .get()
                .unwrap_or_else(|| Size::new(0.0, 0.0));
            Rectangle::new(point, size)
        };

        if rect.y < visible_rect.y {
            // Scroll up to rect
            self.scroll_opt = Some(AbsoluteOffset { x: 0.0, y: rect.y });
            self.scroll_opt
        } else if (rect.y + rect.height) > (visible_rect.y + visible_rect.height) {
            // Scroll down to rect
            self.scroll_opt = Some(AbsoluteOffset {
                x: 0.0,
                y: rect.y + rect.height - visible_rect.height,
            });
            self.scroll_opt
        } else {
            // Do not scroll
            None
        }
    }

    fn rows_per_page(&self) -> usize {
        let viewport_height = self.item_view_size_opt.get().map_or(0.0, |s| s.height);
        let row_height = self
            .select_focus
            .and_then(|i| self.items_opt.as_ref()?.get(i))
            .and_then(|item| item.state.rect_opt.get())
            .map_or(0.0, |r| r.height);
        if row_height > 0.0 && viewport_height > 0.0 {
            (viewport_height / row_height).floor() as usize
        } else {
            1
        }
    }

    fn select_range_start_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_range.map(|r| r.0)?)?;
        item.state.pos_opt.get()
    }

    fn select_first_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let mut first = None;
        for item in items {
            if !item.state.selected {
                continue;
            }

            let (row, col) = match item.state.pos_opt.get() {
                Some(some) => some,
                None => continue,
            };

            first = Some(match first {
                Some((first_row, first_col)) => match row.cmp(&first_row) {
                    Ordering::Less => (row, col),
                    Ordering::Equal => (row, col.min(first_row)),
                    Ordering::Greater => (first_row, first_col),
                },
                None => (row, col),
            });
        }
        first
    }

    fn select_last_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let mut last = None;
        for item in items {
            if !item.state.selected {
                continue;
            }

            let (row, col) = match item.state.pos_opt.get() {
                Some(some) => some,
                None => continue,
            };

            last = Some(match last {
                Some((last_row, last_col)) => match row.cmp(&last_row) {
                    Ordering::Greater => (row, col),
                    Ordering::Equal => (row, col.max(last_row)),
                    Ordering::Less => (last_row, last_col),
                },
                None => (row, col),
            });
        }
        last
    }

    pub(crate) fn close_gallery(&mut self) {
        self.gallery = false;
        self.clear_gallery_decode();
    }

    fn clear_gallery_decode(&mut self) {
        self.gallery_source = None;
        self.gallery_requests.cancel();
        self.large_image_manager.cancel_decoding_except(None);
        self.large_image_manager.clear_cache();
    }

    fn gallery_item(&self) -> Option<&Item> {
        self.items_opt.as_ref()?.get(self.select_focus?)
    }

    fn gallery_revision(item: &Item) -> Option<PreviewRevision> {
        match &item.metadata {
            ItemMetadata::Path { metadata, .. } => Some(PreviewRevision::from_metadata(metadata)),
            _ => None,
        }
    }

    fn trigger_async_decode(&mut self) -> Vec<Command> {
        if !self.gallery {
            return Vec::new();
        }
        let target = self.gallery_item().and_then(|item| {
            let ItemThumbnail::Image(_, Some(dimensions)) = item.thumbnail_opt.as_ref()? else {
                return None;
            };
            if item.mime.type_() != mime::IMAGE || item.mime.subtype() == mime::SVG {
                return None;
            }
            Some((
                (item.path_opt()?.clone(), Self::gallery_revision(item)?),
                *dimensions,
            ))
        });
        if self.gallery_source.as_ref() != target.as_ref().map(|(source, _)| source) {
            self.clear_gallery_decode();
        }
        let Some(((path, revision), dimensions)) = target else {
            return Vec::new();
        };
        self.gallery_source = Some((path.clone(), revision));

        let display_dimensions = self
            .size_opt
            .get()
            .map(|size| (size.width as u32, size.height as u32));
        let (should_decode, target_dimensions, generation) =
            self.large_image_manager
                .try_decode(&path, dimensions, display_dimensions);
        if !should_decode {
            return Vec::new();
        }

        let request = self.gallery_requests.start();
        vec![Command::Iced(
            cosmic::Task::future(async move {
                let decode = decode_large_image(
                    path.clone(),
                    target_dimensions,
                    revision,
                    should_use_tiling(dimensions.0, dimensions.1),
                );
                tokio::select! {
                    biased;
                    _ = request.canceled() => Message::ImageDecodeFailed(path, generation),
                    result = decode => match result {
                        Some((path, width, height, pixels)) => Message::ImageDecoded(
                            path, width, height, pixels, display_dimensions, generation,
                        ),
                        None => Message::ImageDecodeFailed(path, generation),
                    }
                }
            })
            .into(),
        )]
    }

    pub fn change_location(&mut self, location: &Location, history_i_opt: Option<usize>) {
        self.drag_paths = None;
        if &self.location != location {
            self.saved_search_id = None;
        }
        if self.gallery {
            self.close_gallery();
        }
        self.storage_navigation.cancel();
        self.storage_scans.cancel();
        self.storage_metadata.cancel();
        self.pending_metadata.clear();
        self.storage_error = None;
        let location_normalized = location.normalize_uri();
        if location_normalized.path_opt() != self.location.path_opt() {
            self.directory_identity = None;
        }
        if location_normalized != self.location {
            self.folder_filter = None;
        }
        self.location = location_normalized;
        if self.reopened_sort_location.as_ref() != Some(&self.location) {
            self.reopened_sort_location = None;
        }
        self.location_ancestors = self.location.ancestors();
        self.location_title = self.location.title();
        self.edit_location = None;
        self.items_opt = None;
        self.invalidate_listing_order();
        //TODO: remember scroll by location?
        self.scroll_opt = None;
        self.pending_scroll_anchor = None;
        self.search_return_focus = None;
        self.select_focus = None;
        let order = self
            .search
            .as_ref()
            .map_or(SearchOrder::Relevance, |search| search.run.order);
        self.restart_search(order, None, 1, false);
        if self.search.is_none() {
            self.search_origin = None;
        }
        if let Some(history_i) = history_i_opt {
            // Navigating in history
            self.history_i = history_i;
        } else {
            // Truncate history to remove next entries
            self.history.truncate(self.history_i + 1);

            // Compact consecutive matching paths
            {
                let mut remove = false;
                if let Some(last_location) = self.history.last() {
                    if let Location::Network(last_uri, ..) = last_location
                        && let Location::Network(uri, ..) = location
                    {
                        remove = last_uri == uri;
                    } else if let Location::Search(last_scope, ..) = last_location
                        && let Location::Search(scope, ..) = location
                    {
                        remove = last_scope == scope;
                    } else if !matches!(last_location, Location::Search(..))
                        && !matches!(location, Location::Search(..))
                        && let Some(last_path) = last_location.path_opt()
                        && let Some(path) = location.path_opt()
                    {
                        remove = last_path == path;
                    }
                }
                if remove {
                    self.history.pop();
                }
            }

            // Push to the front of history
            self.history_i = self.history.len();
            self.history.push(location.clone());
        }
    }

    pub(crate) fn can_filter_folder(&self) -> bool {
        self.search.is_none() && !matches!(self.mode, Mode::Desktop)
    }

    pub(crate) fn folder_filter_active(&self) -> bool {
        self.folder_filter.is_some()
    }

    pub(crate) fn item_matches_filter(&self, item: &Item) -> bool {
        self.folder_filter
            .as_ref()
            .is_none_or(|filter| filter.matches(item))
    }

    fn filter_allows_item(filter: Option<&FolderFilter>, item: &Item, show_hidden: bool) -> bool {
        filter.is_none_or(|filter| filter.matches(item) && (show_hidden || !item.hidden))
    }

    fn filter_allows_index(&self, index: usize) -> bool {
        self.items_opt
            .as_ref()
            .and_then(|items| items.get(index))
            .is_some_and(|item| {
                Self::filter_allows_item(self.folder_filter.as_ref(), item, self.config.show_hidden)
            })
    }

    pub(crate) fn folder_filter_view(&self) -> Option<Element<'_, Message>> {
        let filter = self.folder_filter.as_ref()?;
        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();
        let input =
            widget::text_input::search_input(fl!("folder-filter-input"), filter.query.as_str())
                .id(self.folder_filter_id.clone())
                .width(Length::Fill)
                .on_input(Message::FolderFilterInput)
                .on_clear(Message::FolderFilterClear);
        Some(
            widget::container(input)
                .padding([space_xxs, space_s])
                .into(),
        )
    }

    pub(crate) fn remember_search_origin(&mut self, focused: Option<widget::Id>) {
        if self.search.is_none() && self.search_origin.is_none() {
            let selection = self
                .selected_locations()
                .into_iter()
                .filter_map(Location::into_path_opt)
                .collect();
            let focus = focused.or_else(|| self.select_focus_id()).map(|id| {
                self.items_opt
                    .iter()
                    .flatten()
                    .find(|item| item.state.button_id == id)
                    .and_then(|item| {
                        let path = item.path_opt()?.clone();
                        let metadata = item.metadata.path_entry_metadata()?;
                        #[cfg(not(unix))]
                        metadata.created().ok()?;
                        Some(SourceGuard::new(path, metadata))
                    })
                    .map_or(SearchReturnFocus::Widget(id), SearchReturnFocus::Item)
            });
            self.search_origin = Some(SearchOrigin {
                location: self.location.clone(),
                selection,
                focus,
            });
        }
    }

    pub(crate) fn leave_search(&mut self) -> Option<Vec<PathBuf>> {
        let Location::Search(scope, ..) = &self.location else {
            return None;
        };
        let origin = self.search_origin.take().unwrap_or_else(|| {
            let location = match scope {
                SearchLocation::Path(path) => Location::Path(path.clone()),
                SearchLocation::Recents => Location::Recents,
                SearchLocation::Trash => Location::Trash,
            };
            SearchOrigin {
                location,
                selection: Vec::new(),
                focus: None,
            }
        });
        self.change_location(&origin.location, None);
        self.search_return_focus = origin.focus;
        Some(origin.selection)
    }

    pub(crate) fn take_search_return_focus(&mut self) -> Option<widget::Id> {
        match self.search_return_focus.take()? {
            SearchReturnFocus::Widget(id) => Some(id),
            SearchReturnFocus::Item(guard) => {
                let items = self.items_opt.as_ref()?;
                let index = items.iter().position(|item| {
                    item.path_opt().is_some_and(|path| path == guard.path())
                        && (self.config.show_hidden || !item.hidden)
                        && item
                            .metadata
                            .path_entry_metadata()
                            .is_some_and(|metadata| guard.matches_metadata(metadata))
                })?;
                self.select_focus = Some(index);
                Some(items[index].state.button_id.clone())
            }
        }
    }

    pub(crate) fn trace_search_input(&self) {
        if let Some(search) = &self.search {
            log::trace!("search input generation={}", search.run.generation);
        }
    }

    pub(crate) fn has_unavailable_path_search(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.root_unavailable)
    }

    pub(crate) fn search_status(&self) -> Option<SearchStatus> {
        self.search.as_ref().map(|search| SearchStatus {
            phase: search.phase,
            source: search.source,
            matched: search.matched,
            excluded_mounts: search.excluded_mounts,
            shown: search.rows.len(),
            has_more: search.has_more,
            order: search.run.order,
            filter: search.run.filter,
            traversal: search.run.traversal,
            page: search.page,
        })
    }

    pub(crate) fn search_controls<'a, M: Clone + 'a>(
        &'a self,
        width: Option<f32>,
        map: impl Fn(Message) -> M + Copy + 'a,
        save: Option<Element<'a, M>>,
    ) -> Option<Element<'a, M>> {
        let status = self.search_status()?;
        let search = self.search.as_ref()?;
        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();

        let mut controls = Vec::<Element<'_, Message>>::with_capacity(4);
        let mut active_options = Vec::with_capacity(4);
        let scope = match &search.run.location {
            SearchLocation::Path(path) => {
                active_options.push(match status.traversal {
                    SearchTraversal::Recursive => fl!("search-folder-and-subfolders"),
                    SearchTraversal::CurrentFolder => fl!("search-current-folder-only"),
                });
                let traversals = [SearchTraversal::Recursive, SearchTraversal::CurrentFolder];
                controls.push(
                    widget::dropdown(
                        vec![
                            fl!("search-folder-and-subfolders"),
                            fl!("search-current-folder-only"),
                        ],
                        traversals
                            .iter()
                            .position(|option| *option == status.traversal),
                        move |index| Message::SearchTraversal(traversals[index]),
                    )
                    .id(self.search_choice_ids[0].clone())
                    .into(),
                );
                fl!("search-by-name-in", location = path.display().to_string())
            }
            SearchLocation::Recents => fl!("search-by-name-in", location = fl!("recents")),
            SearchLocation::Trash => fl!("search-by-name-in", location = fl!("trash")),
        };
        active_options.push(match status.order {
            SearchOrder::Relevance => fl!("search-relevance"),
            SearchOrder::Name => fl!("search-name-order"),
            SearchOrder::Modified => fl!("search-modified-order"),
        });
        match status.filter.kind {
            SearchKind::Any => {}
            SearchKind::File => active_options.push(fl!("file")),
            SearchKind::Folder => active_options.push(fl!("search-folder-kind")),
        }
        match status.filter.modified {
            SearchModified::Any => {}
            SearchModified::Last24Hours => active_options.push(fl!("search-last-24-hours")),
            SearchModified::Last7Days => active_options.push(fl!("search-last-7-days")),
            SearchModified::Last30Days => active_options.push(fl!("search-last-30-days")),
        }

        let orders = [
            SearchOrder::Relevance,
            SearchOrder::Name,
            SearchOrder::Modified,
        ];
        let kinds = [SearchKind::Any, SearchKind::File, SearchKind::Folder];
        let dates = [
            SearchModified::Any,
            SearchModified::Last24Hours,
            SearchModified::Last7Days,
            SearchModified::Last30Days,
        ];
        controls.extend([
            widget::dropdown(
                vec![
                    fl!("search-relevance"),
                    fl!("search-name-order"),
                    fl!("search-modified-order"),
                ],
                orders.iter().position(|option| *option == status.order),
                move |index| Message::SearchSort(orders[index]),
            )
            .id(self.search_choice_ids[1].clone())
            .into(),
            widget::dropdown(
                vec![
                    fl!("search-any-kind"),
                    fl!("file"),
                    fl!("search-folder-kind"),
                ],
                kinds
                    .iter()
                    .position(|option| *option == status.filter.kind),
                move |index| {
                    Message::SearchFilter(SearchFilter {
                        kind: kinds[index],
                        ..status.filter
                    })
                },
            )
            .id(self.search_choice_ids[2].clone())
            .into(),
            widget::dropdown(
                vec![
                    fl!("search-any-date"),
                    fl!("search-last-24-hours"),
                    fl!("search-last-7-days"),
                    fl!("search-last-30-days"),
                ],
                dates
                    .iter()
                    .position(|option| *option == status.filter.modified),
                move |index| {
                    Message::SearchFilter(SearchFilter {
                        modified: dates[index],
                        ..status.filter
                    })
                },
            )
            .id(self.search_choice_ids[3].clone())
            .into(),
        ]);

        // Use ordinary rows and columns so the layout keeps child accessibility nodes.
        let width = width
            .or_else(|| self.size_opt.get().map(|size| size.width))
            .unwrap_or_default();
        let compact = width < 630.0;
        let controls: Element<'_, Message> = if !compact {
            widget::row::with_children(controls)
                .spacing(space_xxs)
                .into()
        } else {
            let mut rows = widget::column::with_capacity(4).spacing(space_xxs);
            let mut controls = controls.into_iter();
            while let Some(first) = controls.next() {
                let mut row = widget::row::with_capacity(2).spacing(space_xxs).push(first);
                if width >= 320.0
                    && let Some(second) = controls.next()
                {
                    row = row.push(second);
                }
                rows = rows.push(row);
            }
            rows.into()
        };
        #[cfg(feature = "a11y")]
        let controls = mouse_area::MouseArea::new(controls)
            .a11y_group(self.search_controls_id.clone(), fl!("search-options"));

        let message = match status.phase {
            SearchPhase::Idle => fl!("search-enter-filename"),
            SearchPhase::Scanning => fl!(
                "search-running",
                shown = status.shown,
                matched = status.matched
            ),
            SearchPhase::Complete if status.matched == 0 => fl!("no-results"),
            SearchPhase::Complete => fl!(
                "search-complete",
                shown = status.shown,
                matched = status.matched
            ),
            SearchPhase::Partial => fl!(
                "search-partial",
                shown = status.shown,
                matched = status.matched
            ),
            SearchPhase::Stopped => fl!(
                "search-stopped",
                shown = status.shown,
                matched = status.matched
            ),
            SearchPhase::Inaccessible => fl!("search-inaccessible"),
            SearchPhase::Unavailable => fl!("search-unavailable"),
        };
        let mount_exclusions = (status.excluded_mounts > 0)
            .then(|| fl!("search-excluded-mounts", count = status.excluded_mounts));
        #[cfg(feature = "a11y")]
        let status_text = {
            let announcement = if status.phase == SearchPhase::Scanning {
                fl!("search-running-announcement")
            } else if let Some(exclusions) = &mount_exclusions {
                format!("{message} {exclusions}")
            } else {
                message.clone()
            };
            crate::mouse_area::MouseArea::new(widget::text::body(message).width(Length::Fill))
                .a11y_status(self.search_status_id.clone(), announcement)
        };
        #[cfg(not(feature = "a11y"))]
        let status_text = widget::text::body(message).width(Length::Fill);
        let mut status_row = widget::row::with_capacity(3)
            .align_y(Alignment::Center)
            .spacing(space_xxs)
            .push(status_text);
        if status.page > 1 {
            status_row = status_row.push(widget::text::caption(fl!(
                "search-page",
                page = status.page
            )));
        }
        if status.phase == SearchPhase::Scanning {
            status_row = status_row.push(
                widget::button::standard(fl!("search-stop"))
                    .id(widget::Id::new(format!(
                        "tab-{}-search-stop",
                        self.widget_namespace
                    )))
                    .on_press(Message::SearchStop),
            );
        }
        if matches!(
            status.phase,
            SearchPhase::Partial
                | SearchPhase::Stopped
                | SearchPhase::Inaccessible
                | SearchPhase::Unavailable
        ) {
            status_row = status_row
                .push(widget::button::text(fl!("try-again")).on_press(Message::SearchSubmit));
        }
        if status.has_more && matches!(status.phase, SearchPhase::Complete | SearchPhase::Partial) {
            status_row = status_row
                .push(widget::button::text(fl!("search-more")).on_press(Message::SearchMore));
        }

        if status.source != SearchSource::Direct {
            status_row = status_row.push(
                widget::button::text(fl!("search-direct-retry"))
                    .on_press(Message::SearchDirectRetry),
            );
        }
        let provenance = match status.source {
            SearchSource::Direct => None,
            SearchSource::DirectIndexRebuild if status.phase == SearchPhase::Scanning => {
                Some(fl!("search-index-rebuilding"))
            }
            SearchSource::DirectIndexRebuild => Some(fl!("search-index-built")),
            SearchSource::Indexed {
                entries,
                age_seconds,
            } => Some(fl!(
                "search-index-provenance",
                entries = entries,
                age = age_seconds
            )),
            SearchSource::IndexDegraded => Some(fl!("search-index-degraded")),
        };
        let scope_text = widget::text::caption(scope.clone())
            .width(Length::Fill)
            .ellipsize(text::Ellipsize::Middle(text::EllipsizeHeightLimit::Lines(
                1,
            )));
        let mut scope_row = widget::row::with_capacity(3)
            .spacing(space_xxs)
            .align_y(Alignment::Center)
            .push(widget::tooltip(
                scope_text,
                widget::text::body(scope),
                widget::tooltip::Position::Bottom,
            ));
        if compact {
            let disclosure = widget::button::text(fl!("search-options"))
                .trailing_icon(widget::icon::from_name(if search.options_open {
                    "pan-up-symbolic"
                } else {
                    "pan-down-symbolic"
                }))
                .id(self.search_options_id.clone())
                .padding([space_xxs, space_xxs])
                .on_press(Message::SearchOptions(!search.options_open));
            #[cfg(feature = "a11y")]
            let disclosure = mouse_area::MouseArea::new(disclosure)
                .a11y_disclosure(self.search_options_id.clone(), search.options_open);
            scope_row = scope_row.push(Element::from(disclosure).map(map));
        }
        if let Some(save) = save {
            scope_row = scope_row.push(save);
        }
        let mut column = widget::column::with_capacity(4)
            .spacing(space_xxs)
            .push(scope_row);
        let inline_phase = (490.0..630.0).contains(&width)
            && !search.options_open
            && status.phase == SearchPhase::Complete
            && status.source == SearchSource::Direct
            && !status.has_more
            && status.page == 1;
        let mut phase = Some(Element::from(status_row.width(Length::Fill)).map(map));
        if compact {
            let active = widget::text::caption(active_options.join(" · "));
            if inline_phase && let Some(phase) = phase.take() {
                column = column.push(
                    widget::row::with_capacity(2)
                        .push(active.width(Length::FillPortion(5)))
                        .push(widget::container(phase).width(Length::FillPortion(4)))
                        .spacing(space_xxs)
                        .align_y(Alignment::Center),
                );
            } else {
                column = column.push(active);
            }
        }
        if matches!(search.run.location, SearchLocation::Path(_))
            && status.traversal == SearchTraversal::Recursive
            && (!compact || search.options_open)
        {
            column = column.push(widget::text::caption(fl!("search-traversal-limit")));
        }
        if let Some(provenance) = provenance {
            column = column.push(widget::text::caption(provenance));
        }
        if let Some(exclusions) = mount_exclusions {
            column = column.push(widget::text::caption(exclusions));
        }
        if !compact || search.options_open {
            column = column.push(Element::from(controls).map(map));
        }
        if let Some(phase) = phase {
            column = column.push(phase);
        }
        Some(
            widget::container(column)
                .padding([if compact { 0 } else { space_xxs }, space_s])
                .width(Length::Fill)
                .into(),
        )
    }

    pub(crate) fn restore_search_selection(&mut self, paths: Vec<PathBuf>) {
        if let Some(search) = &mut self.search {
            search.restore_selection = paths.into_iter().collect();
        }
    }

    pub(crate) fn restore_search_preferences(
        &mut self,
        preferences: crate::saved_search::SearchPreferences,
    ) {
        self.restart_search(preferences.order, None, 1, true);
        if let Some(search) = &mut self.search {
            search.run.filter = preferences.filter;
            search.run.traversal = preferences.traversal;
        }
    }

    pub(crate) fn set_dialog_item_filter(&mut self, filter: Option<Arc<DialogItemFilter>>) {
        self.dialog_item_filter = filter;
        if let Some(search) = &self.search {
            self.restart_search(search.run.order, None, 1, true);
        }
    }

    fn restart_search(
        &mut self,
        order: SearchOrder,
        cursor: Option<RankKey>,
        page: usize,
        immediate: bool,
    ) {
        let previous = self.search.take();
        self.search = SearchState::new(&self.location, self.config.icon_sizes, order);
        if let Some(search) = &mut self.search {
            if let Some(previous) = &previous
                && previous.run.location == search.run.location
            {
                search.root_unavailable = previous.root_unavailable;
                search.options_open = previous.options_open;
                if search.phase != SearchPhase::Idle {
                    search.run.filter = previous.run.filter;
                }
                search.run.traversal = previous.run.traversal;
                if cursor.is_some() {
                    search.run.filter_at = previous.run.filter_at;
                }
            }
            search.run.dialog_filter = self.dialog_item_filter.clone();
            search.run.directory_identity = self.directory_identity.clone();
            search.run.cursor = cursor;
            search.run.immediate = immediate;
            search.page = page;
            self.items_opt = Some(Vec::new());
            self.invalidate_listing_order();
            self.scroll_opt = None;
            self.select_focus = None;
            self.select_range = None;
            self.clicked = None;
            self.last_right_click = None;
        }
    }

    fn current_search_row(&self, key: &SearchRowKey) -> Option<usize> {
        let search = self.search.as_ref()?;
        (search.run.generation == key.generation)
            .then(|| search.rows.iter().position(|row| row.path() == key.path))
            .flatten()
    }

    pub(crate) fn click_index(&self, message: &Message) -> Option<usize> {
        match message {
            Message::Click(index) => *index,
            Message::SearchRow(key, SearchRowInteraction::Click) => self.current_search_row(key),
            _ => None,
        }
    }

    fn apply_search_update(&mut self, update: &SearchUpdate) {
        let Some(search) = &mut self.search else {
            return;
        };
        if !search.accepts(update) {
            return;
        }
        let observed_root = update.directory_identity.as_ref().filter(|observed| {
            search
                .run
                .directory_identity
                .as_ref()
                .is_none_or(|expected| expected == *observed)
        });
        if matches!(search.run.location, SearchLocation::Path(_)) {
            // A retry inherits the previous failure until this worker can read the expected root.
            if matches!(
                update.phase,
                SearchPhase::Unavailable | SearchPhase::Inaccessible
            ) {
                search.root_unavailable = true;
            } else if observed_root.is_some() {
                search.root_unavailable = false;
            }
        }
        if let Some(identity) = observed_root {
            self.directory_identity = Some(identity.clone());
            search.run.directory_identity = Some(identity.clone());
        }

        let old_items = self.items_opt.take().unwrap_or_default();
        let mut new_indices = vec![None; old_items.len()];
        let mut by_path: HashMap<_, _> = search
            .rows
            .drain(..)
            .zip(old_items)
            .enumerate()
            .map(|(index, (rank, item))| (rank.path().to_path_buf(), (index, item)))
            .collect();
        let mut items = Vec::with_capacity(update.rows.len());
        let mut restored_focus = None;
        for row in &update.rows {
            let path = row.rank.path();
            let item = if let Some((index, item)) = by_path.remove(path) {
                new_indices[index] = Some(items.len());
                Some(item)
            } else {
                row.item.lock().unwrap().take()
            };
            if let Some(mut item) = item {
                if search.restore_selection.remove(path) {
                    item.state.selected = true;
                    restored_focus = Some(items.len());
                }
                items.push(item);
                search.rows.push(row.rank.clone());
            }
        }
        let remap = |index: usize| new_indices.get(index).copied().flatten();
        self.select_focus = self.select_focus.and_then(remap).or(restored_focus);
        self.select_range = self
            .select_range
            .and_then(|(start, end)| Some((remap(start)?, remap(end)?)));
        self.clicked = self.clicked.and_then(remap);
        self.last_right_click = self.last_right_click.and_then(remap);
        self.items_opt = Some(items);
        search.phase = update.phase;
        search.source = update.source;
        search.matched = update.matched;
        search.excluded_mounts = update.excluded_mounts;
        search.has_more = update.has_more;
        log::trace!(
            "search apply generation={} phase={:?} source={:?} matched={} visible={} first_tier={:?} elapsed={:?}",
            update.generation,
            update.phase,
            update.source,
            update.matched,
            search.rows.len(),
            search.rows.first().map(RankKey::quality),
            search.run.elapsed()
        );
        self.invalidate_listing_order();
    }

    pub(crate) fn apply_scan_location(
        &mut self,
        location: Location,
        ancestors: Vec<(Location, String)>,
        title: String,
    ) {
        self.location = location;
        self.location_ancestors = ancestors;
        self.location_title = title;
        if let Some(current) = self.history.get_mut(self.history_i) {
            current.clone_from(&self.location);
        }
    }

    pub(crate) fn refresh_metadata(&mut self, paths: Vec<PathBuf>) -> cosmic::Task<Message> {
        self.pending_metadata.extend(paths);
        if self.pending_metadata.is_empty() || self.storage_metadata.is_pending() {
            return cosmic::Task::none();
        }
        let paths = std::mem::take(&mut self.pending_metadata);
        let location = self.location.clone();
        let request = self.storage_metadata.start();
        let id = request.id();
        cosmic::Task::future(async move {
            let metadata = request
                .run_background(&location, "watcher-metadata", move || {
                    paths
                        .into_iter()
                        .filter_map(|path| {
                            fs::metadata(&path).ok().map(|metadata| (path, metadata))
                        })
                        .collect()
                })
                .await
                .unwrap_or_default();
            Message::StorageMetadata(id, metadata)
        })
    }

    fn queue_storage_navigation(
        &mut self,
        location: Location,
        history_index: Option<usize>,
        resolve: impl FnOnce() -> Option<NavigationOutcome> + Send + 'static,
    ) -> Command {
        let request = self.storage_navigation.start();
        let id = request.id();
        Command::Iced(
            cosmic::Task::future(async move {
                let outcome = request.run(&location, "navigate", resolve).await.flatten();
                Message::StorageLocationResolved(id, outcome, history_index)
            })
            .into(),
        )
    }

    pub fn update(&mut self, message: Message, modifiers: Modifiers) -> Vec<Command> {
        let _listing_trace = ListingUpdateTrace::start(
            &message,
            modifiers,
            self.items_opt.as_ref().map_or(0, Vec::len),
        );
        let mut commands = Vec::new();
        let mut cd = None;
        let mut history_i_opt = None;
        let mut navigation_outcome = None;
        let mut open_file_destination = false;
        let mod_ctrl = modifiers.contains(Modifiers::CTRL) && self.mode.multiple();
        let mod_shift = modifiers.contains(Modifiers::SHIFT) && self.mode.multiple();
        match message {
            Message::AddNetworkDrive => {
                commands.push(Command::AddNetworkDrive);
            }
            Message::AutoScroll(auto_scroll) => {
                commands.push(Command::AutoScroll(auto_scroll));
            }
            Message::ClickRelease(click_i_opt) => {
                self.drag_pressed_row = None;
                let click_i_opt = click_i_opt.filter(|&index| self.filter_allows_index(index));
                // Single click to open.
                if !mod_ctrl && self.config.single_click {
                    let mut paths_to_open = Vec::new();
                    if let Some(ref mut items) = self.items_opt {
                        for (i, item) in items.iter_mut().enumerate() {
                            if Some(i) == click_i_opt {
                                if let Some(location) = &item.location_opt {
                                    if item.metadata.is_dir() {
                                        cd = Some(location.clone());
                                    } else if let Some(path) = location.path_opt() {
                                        paths_to_open.push(path.clone());
                                    } else {
                                        log::warn!("no path for item {item:?}");
                                    }
                                } else {
                                    log::warn!("no location for item {item:?}");
                                }
                            }
                        }
                    }
                    if !paths_to_open.is_empty() {
                        commands.push(Command::OpenFile(paths_to_open));
                    }
                }

                let mut selection_changed = false;
                if click_i_opt != self.clicked.take()
                    && let Some(ref mut items) = self.items_opt
                {
                    for (i, item) in items.iter_mut().enumerate() {
                        if mod_ctrl {
                            if Some(i) == click_i_opt && item.state.selected {
                                item.state.selected = false;
                                self.select_range = None;
                                selection_changed = true;
                            }
                        } else if Some(i) != click_i_opt && item.state.selected {
                            item.state.selected = false;
                            selection_changed = true;
                        }
                    }
                }
                if selection_changed && self.drag_paths.is_some() {
                    self.capture_drag_paths(if mod_ctrl { None } else { click_i_opt });
                }
            }
            Message::DragEnd => {
                self.drag_pressed_row = None;
                self.clicked = None;
            }
            Message::PreviewViewportReady => {}
            Message::DoubleClick(click_i_opt) => {
                let click_i_opt = click_i_opt.filter(|&index| self.filter_allows_index(index));
                if let Some(clicked_item) = self
                    .items_opt
                    .as_ref()
                    .and_then(|items| click_i_opt.and_then(|click_i| items.get(click_i)))
                {
                    if let Some(location) = &clicked_item.location_opt {
                        if clicked_item.metadata.is_dir() {
                            cd = Some(location.clone());
                        } else if let Some(path) = location.path_opt() {
                            commands.push(Command::OpenFile(vec![path.clone()]));
                        } else {
                            log::warn!("no path for item {clicked_item:?}");
                        }
                    } else {
                        log::warn!("no location for item {clicked_item:?}");
                    }
                } else {
                    log::warn!("no item for click index {click_i_opt:?}");
                }
            }
            Message::Click(click_i_opt) => {
                let click_i_opt = click_i_opt.filter(|&index| self.filter_allows_index(index));
                self.drag_pressed_row = click_i_opt;
                let previous_drag_paths = self.drag_paths.take();
                self.edit_location = None;
                if click_i_opt.is_none() {
                    self.clicked = click_i_opt;
                }

                if mod_shift {
                    if let Some(click_i) = click_i_opt {
                        self.select_range = self
                            .select_range
                            .map_or(Some((click_i, click_i)), |r| Some((r.0, click_i)));
                        if let Some(range) = self.select_range {
                            let range_min = range.0.min(range.1);
                            let range_max = range.0.max(range.1);
                            // A sorted tab's items can't be linearly selected
                            // Let's say we have:
                            // index | file
                            // 0     | file0
                            // 1     | file1
                            // 2     | file2
                            // This is both the default sort and internal ordering
                            // When sorted it may be displayed as:
                            // 1     | file1
                            // 0     | file0
                            // 2     | file2
                            // However, the internal ordering is still the same thus
                            // linearly selecting items doesn't work. Shift selecting
                            // file0 and file2 would select indices 0 to 2 when it should
                            // select indices 0 AND 2 from items_opt
                            let indices = self.visible_indices().unwrap_or_default();

                            // Find the true indices for the min and max element w.r.t.
                            // a sorted tab.
                            let min = indices
                                .iter()
                                .copied()
                                .position(|offset| offset == range_min)
                                .unwrap_or_default();
                            // We can't skip `min_real` elements here because the index of
                            // `max` may actually be before `min` in a sorted tab
                            let max = indices
                                .iter()
                                .copied()
                                .position(|offset| offset == range_max)
                                .unwrap_or(indices.len());
                            let min_real = min.min(max);
                            let max_real = max.max(min);

                            if let Some(ref mut items) = self.items_opt {
                                for index in indices
                                    .iter()
                                    .copied()
                                    .skip(min_real)
                                    .take(max_real - min_real + 1)
                                {
                                    if let Some(item) = items.get_mut(index) {
                                        if item.hidden {
                                            if self.config.show_hidden {
                                                item.state.selected = true;
                                            }
                                        } else {
                                            item.state.selected = true;
                                        }
                                    }
                                }
                            }
                        }
                        self.clicked = click_i_opt;
                        self.select_focus = click_i_opt;
                        self.capture_drag_paths(None);
                    }
                } else {
                    let dont_unset = mod_ctrl
                        || self.items_opt.as_ref().is_some_and(|items| {
                            click_i_opt
                                .and_then(|index| items.get(index))
                                .is_some_and(|item| {
                                    item.state.selected && (self.config.show_hidden || !item.hidden)
                                })
                        });
                    let mut selection_click = None;
                    if let Some(ref mut items) = self.items_opt {
                        if !dont_unset {
                            for (i, item) in items.iter_mut().enumerate() {
                                if Some(i) != click_i_opt && item.state.selected {
                                    self.clicked = click_i_opt;
                                    item.state.selected = false;
                                }
                            }
                        }
                        if let Some(i) = click_i_opt
                            && let Some(item) = items.get_mut(i)
                        {
                            // Filter out selection if it does not match dialog kind
                            let can_select = item.metadata.is_dir()
                                || !matches!(&self.mode, Mode::Dialog(dialog) if dialog.is_dir());
                            if can_select {
                                let already_selected = item.state.selected;
                                if !already_selected {
                                    self.clicked = click_i_opt;
                                    item.state.selected = true;
                                }
                                self.select_range = Some((i, i));
                                self.select_focus = click_i_opt;
                                selection_click = Some((i, already_selected));
                            }
                        }
                    }
                    if let Some((index, already_selected)) = selection_click {
                        if dont_unset && already_selected && previous_drag_paths.is_some() {
                            self.drag_paths = previous_drag_paths;
                        } else {
                            self.capture_drag_paths((!dont_unset).then_some(index));
                        }
                    }
                }
            }
            Message::Config(config) => {
                // View is preserved for existing tabs
                let view = self.config.view;
                let military_time_changed = self.config.military_time != config.military_time;
                let show_hidden_changed = self.config.show_hidden != config.show_hidden;
                self.config = config;
                self.config.view = view;
                if show_hidden_changed {
                    self.invalidate_visible_order();
                }
                if military_time_changed {
                    self.date_time_formatter = date_time_formatter(self.config.military_time);
                    self.time_formatter = time_formatter(self.config.military_time);
                }
                if show_hidden_changed && let Location::Search(path, term, ..) = &self.location {
                    cd = Some(Location::Search(
                        path.clone(),
                        term.clone(),
                        self.config.show_hidden,
                        Instant::now(),
                    ));
                }
                if show_hidden_changed
                    && let Some(filter) = &self.folder_filter
                    && let Some(items) = &mut self.items_opt
                {
                    filter.clear_filtered_selection(items, self.config.show_hidden);
                    if self
                        .select_focus
                        .is_some_and(|index| !self.filter_allows_index(index))
                    {
                        self.select_focus = None;
                    }
                }
                // Unhighlight all items when config changes
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        item.state.highlighted = false;
                    }
                }
            }
            Message::ContextAction(action) => {
                commands.push(Command::Action(action));
            }
            Message::RunContextAction(action) => {
                commands.push(Command::RunContextAction(action));
            }
            Message::RightClickBackground => {
                self.drag_paths = None;
                self.edit_location = None;

                //TODO: hack for clearing selecting when right clicking empty space
                if self.last_right_click.take().is_none()
                    && let Some(ref mut items) = self.items_opt
                {
                    for item in items.iter_mut() {
                        item.state.selected = false;
                    }
                }
            }
            Message::Surface(action) => {
                commands.push(Command::Surface(action));
            }
            Message::LocationContextMenuIndex(index) => {
                self.location_context_menu_index = index;
            }
            Message::LocationMenuAction(action) => {
                let path_for_index = |ancestor_index| {
                    self.location
                        .path_opt()
                        .and_then(|path| path.ancestors().nth(ancestor_index))
                        .map(Path::to_path_buf)
                };
                match action {
                    LocationMenuAction::OpenInNewTab(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            commands.push(Command::OpenInNewTab(path));
                        }
                    }
                    LocationMenuAction::OpenInNewWindow(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            commands.push(Command::OpenInNewWindow(path));
                        }
                    }
                    LocationMenuAction::Preview(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            //TODO: blocking code, run in command
                            match item_from_path(&path, IconSizes::default()) {
                                Ok(item) => {
                                    commands.push(Command::Preview(PreviewKind::Custom(
                                        PreviewItem(Box::new(item)),
                                    )));
                                }
                                Err(err) => {
                                    log::warn!(
                                        "failed to get item from path {}: {}",
                                        path.display(),
                                        err
                                    );
                                }
                            }
                        }
                    }
                    LocationMenuAction::AddToSidebar(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            commands.push(Command::AddToSidebar(path));
                        } else {
                            log::warn!(
                                "no ancestor {ancestor_index} for location {:?}",
                                self.location
                            );
                        }
                    }
                }
            }
            Message::Drag(rect_opt) => {
                if let Some(rect) = rect_opt {
                    if self.mode.multiple() {
                        self.select_rect(rect, mod_ctrl, mod_shift);
                    }
                    if self.select_focus.take().is_some() {
                        // Unfocus currently focused button
                        commands.push(Command::Iced(
                            widget::button::focus(widget::Id::unique()).into(),
                        ));
                    }
                }
            }
            Message::EditLocation(edit_location) => {
                self.edit_location = edit_location;
                if self.edit_location.is_some() {
                    commands.push(Command::Iced(
                        widget::text_input::focus(self.edit_location_id.clone()).into(),
                    ));
                }
            }
            Message::EditLocationComplete(selected) => {
                if let Some(mut edit_location) = self.edit_location.take()
                    && !matches!(edit_location.location, Location::Network(..))
                {
                    edit_location.selected = Some(selected);
                    cd = edit_location.resolve();
                }
            }
            Message::EditLocationEnable => {
                commands.push(Command::Iced(
                    widget::text_input::focus(self.edit_location_id.clone()).into(),
                ));
                self.edit_location = Some(self.location.clone().into());
            }
            Message::EditLocationSubmit => {
                if let Some(mut edit_location) = self.edit_location.take() {
                    let typed_opt = match &edit_location.location {
                        Location::Path(path) => path.to_str().map(str::to_string),
                        Location::Network(uri, ..) => Some(uri.clone()),
                        _ => None,
                    };
                    let mut typed_uri = false;
                    if let Some(typed) = typed_opt {
                        match typed.trim().parse::<url::Url>() {
                            Ok(url) if url.scheme() != "file" && url.has_host() => {
                                let uri = url.as_str().to_string();
                                edit_location = Location::Network(uri.clone(), uri, None)
                                    .normalize_uri()
                                    .into();
                                typed_uri = true;
                            }
                            Err(_) if matches!(edit_location.location, Location::Network(..)) => {
                                edit_location = Location::Path(PathBuf::from(typed)).into();
                            }
                            _ => {}
                        }
                    }

                    let desktop = matches!(self.mode, Mode::Desktop);
                    commands.push(self.queue_storage_navigation(
                        edit_location.location.clone(),
                        None,
                        move || {
                            // Prefer an existing exact path over a completion.
                            if edit_location.selected.is_none()
                                && edit_location
                                    .completions
                                    .as_ref()
                                    .is_some_and(|completions| !completions.is_empty())
                                && edit_location
                                    .location
                                    .path_opt()
                                    .is_some_and(|path| !path.exists())
                            {
                                edit_location.selected = Some(0);
                            }

                            let location = edit_location
                                .resolve()
                                .or_else(|| typed_uri.then_some(edit_location.location))?;
                            resolve_navigation(location, false, desktop)
                        },
                    ));
                }
            }
            Message::EditLocationTab => {
                if let Some(edit_location) = &mut self.edit_location {
                    edit_location.select(!modifiers.contains(Modifiers::SHIFT));
                }
            }
            Message::OpenInNewTab(path) => {
                commands.push(Command::OpenInNewTab(path));
            }
            Message::ClearRecents => {
                commands.push(Command::ClearRecents);
            }
            Message::EmptyTrash => {
                commands.push(Command::EmptyTrash);
            }
            #[cfg(feature = "desktop")]
            Message::ExecEntryAction(path, action) => {
                let lang_id = crate::localize::LANGUAGE_LOADER.current_language();
                let language = lang_id.language.as_str();
                match path.map_or_else(
                    || {
                        let items = self.items_opt.as_deref()?;
                        items
                            .iter()
                            .find(|&item| item.state.selected)
                            .and_then(|item| {
                                let location = item.location_opt.as_ref()?;
                                let path = location.path_opt()?;
                                cosmic::desktop::load_desktop_file(&[language.into()], path.into())
                            })
                    },
                    |path| cosmic::desktop::load_desktop_file(&[language.into()], path),
                ) {
                    Some(entry) => commands.push(Command::ExecEntryAction(entry, action)),
                    None => log::warn!("Invalid desktop entry path passed to ExecEntryAction"),
                }
            }
            Message::Gallery(gallery) => {
                if gallery {
                    self.gallery = true;
                    commands.push(Command::Iced(
                        widget::button::focus(self.gallery_close_id.clone()).into(),
                    ));
                    commands.extend(self.trigger_async_decode());
                } else {
                    self.close_gallery();
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::GalleryPrevious | Message::GalleryNext => {
                let mut pos_opt = None;
                if let Some(mut indices) = self.column_sort() {
                    if matches!(message, Message::GalleryPrevious) {
                        indices.reverse();
                    }
                    let mut found = false;
                    for (index, item) in indices {
                        if self.select_focus.is_none() {
                            found = true;
                        }
                        if self.select_focus == Some(index) {
                            found = true;
                            continue;
                        }
                        if found && item.can_gallery() {
                            pos_opt = item.state.pos_opt.get();
                            if pos_opt.is_some() {
                                break;
                            }
                        }
                    }
                }
                if let Some((row, col)) = pos_opt {
                    // Should mod_shift be available?
                    self.select_position(row, col, mod_shift);

                    commands.extend(self.trigger_async_decode());
                }
                if let Some(offset) = self.select_focus_scroll() {
                    commands.push(Command::Iced(
                        scrollable::scroll_to(
                            self.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(offset.x),
                                y: Some(offset.y),
                            },
                        )
                        .into(),
                    ));
                }
            }
            Message::GalleryToggle => {
                if self.gallery {
                    commands.extend(self.update(Message::Gallery(false), modifiers));
                } else if let Some(indices) = self.column_sort() {
                    let mut selected = indices
                        .into_iter()
                        .filter(|(_, item)| item.state.selected && !item.metadata.is_dir());
                    if let Some((first, item)) = selected.next() {
                        let index = if item.can_gallery() {
                            Some(first)
                        } else if let Some((next, item)) = selected.next() {
                            item.can_gallery().then_some(next).or_else(|| {
                                selected
                                    .find_map(|(index, item)| item.can_gallery().then_some(index))
                            })
                        } else {
                            Some(first)
                        };
                        if let Some(index) = index {
                            if !self
                                .gallery_item()
                                .is_some_and(|item| item.state.selected && item.can_gallery())
                            {
                                self.select_focus = Some(index);
                            }
                            commands.extend(self.update(Message::Gallery(true), modifiers));
                        }
                    }
                }
            }
            Message::GoNext => {
                if let Some(history_i) = self.history_i.checked_add(1)
                    && let Some(location) = self.history.get(history_i)
                {
                    cd = Some(location.clone());
                    history_i_opt = Some(history_i);
                }
            }
            Message::GoPrevious => {
                if let Some(history_i) = self.history_i.checked_sub(1)
                    && let Some(location) = self.history.get(history_i)
                {
                    cd = Some(location.clone());
                    history_i_opt = Some(history_i);
                }
            }
            Message::ItemDown => {
                self.dehighlight_all();
                if let Some(edit_location) = &mut self.edit_location {
                    edit_location.select(true);
                } else if self.gallery {
                    commands.append(&mut self.update(Message::GalleryNext, modifiers));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_last_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select last item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }

                        //TODO: Shift modifier should select items in between
                        // Try to select item in next row
                        if !self.select_position(row + 1, col, mod_shift) {
                            // Ensure current item is still selected if there are no other items
                            self.select_position(row, col, mod_shift);
                        }
                    } else {
                        // Select first item
                        //TODO: select first in scroll
                        self.select_position(0, 0, mod_shift);
                    }
                    if let Some(offset) = self.select_focus_scroll() {
                        commands.push(Command::Iced(
                            scrollable::scroll_to(
                                self.scrollable_id.clone(),
                                AbsoluteOffset {
                                    x: Some(offset.x),
                                    y: Some(offset.y),
                                },
                            )
                            .into(),
                        ));
                    }
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::ItemPageDown => {
                self.dehighlight_all();
                if let Some((row, col)) = self.select_focus_pos_opt().or(self.select_last_pos_opt())
                {
                    if self.select_focus.is_none() {
                        self.select_position(row, col, mod_shift);
                    }

                    let rows_per_page = self.rows_per_page().max(1);
                    let target_row = row.saturating_add(rows_per_page);

                    if !self.select_position(target_row, col, mod_shift) {
                        // Fall back to the last item at or before target_row
                        let best = self.items_opt.as_ref().and_then(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.state.pos_opt.get())
                                .filter(|(r, _)| *r <= target_row)
                                .max()
                        });
                        if let Some((best_row, best_col)) = best {
                            self.select_position(best_row, best_col, mod_shift);
                        }
                    }
                } else {
                    self.select_position(0, 0, mod_shift);
                }
                if let Some(offset) = self.select_focus_scroll() {
                    commands.push(Command::Iced(
                        scrollable::scroll_to(
                            self.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(offset.x),
                                y: Some(offset.y),
                            },
                        )
                        .into(),
                    ));
                }
                if let Some(id) = self.select_focus_id() {
                    commands.push(Command::Iced(widget::button::focus(id).into()));
                }
            }
            Message::ItemPageUp => {
                self.dehighlight_all();
                if let Some((row, col)) =
                    self.select_focus_pos_opt().or(self.select_first_pos_opt())
                {
                    if self.select_focus.is_none() {
                        self.select_position(row, col, mod_shift);
                    }

                    let rows_per_page = self.rows_per_page().max(1);
                    let target_row = row.saturating_sub(rows_per_page);

                    if !self.select_position(target_row, col, mod_shift) {
                        // Fall back to the first item at or after target_row
                        let best = self.items_opt.as_ref().and_then(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.state.pos_opt.get())
                                .filter(|(r, _)| *r >= target_row)
                                .min()
                        });
                        if let Some((best_row, best_col)) = best {
                            self.select_position(best_row, best_col, mod_shift);
                        }
                    }
                } else {
                    self.select_position(0, 0, mod_shift);
                }
                if let Some(offset) = self.select_focus_scroll() {
                    commands.push(Command::Iced(
                        scrollable::scroll_to(
                            self.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(offset.x),
                                y: Some(offset.y),
                            },
                        )
                        .into(),
                    ));
                }
                if let Some(id) = self.select_focus_id() {
                    commands.push(Command::Iced(widget::button::focus(id).into()));
                }
            }
            Message::ItemLeft => {
                self.dehighlight_all();
                if self.gallery {
                    commands.append(&mut self.update(Message::GalleryPrevious, modifiers));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_first_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select first item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }

                        // Try to select previous item in current row
                        if !col
                            .checked_sub(1)
                            .is_some_and(|col| self.select_position(row, col, mod_shift))
                        {
                            // Try to select last item in previous row
                            if !row.checked_sub(1).is_some_and(|row| {
                                let mut col = 0;
                                if let Some(ref items) = self.items_opt {
                                    for item in items {
                                        match item.state.pos_opt.get() {
                                            Some((item_row, item_col)) if item_row == row => {
                                                col = col.max(item_col);
                                            }
                                            _ => continue,
                                        }
                                    }
                                }
                                self.select_position(row, col, mod_shift)
                            }) {
                                // Ensure current item is still selected if there are no other items
                                self.select_position(row, col, mod_shift);
                            }
                        }
                    } else {
                        // Select first item
                        //TODO: select first in scroll
                        self.select_position(0, 0, mod_shift);
                    }
                    if let Some(offset) = self.select_focus_scroll() {
                        commands.push(Command::Iced(
                            scrollable::scroll_to(
                                self.scrollable_id.clone(),
                                AbsoluteOffset {
                                    x: Some(offset.x),
                                    y: Some(offset.y),
                                },
                            )
                            .into(),
                        ));
                    }
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::ItemRight => {
                self.dehighlight_all();
                if self.gallery {
                    commands.append(&mut self.update(Message::GalleryNext, modifiers));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_last_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select last item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }
                        // Try to select next item in current row
                        if !self.select_position(row, col + 1, mod_shift) {
                            // Try to select first item in next row
                            if !self.select_position(row + 1, 0, mod_shift) {
                                // Ensure current item is still selected if there are no other items
                                self.select_position(row, col, mod_shift);
                            }
                        }
                    } else {
                        // Select first item
                        //TODO: select first in scroll
                        self.select_position(0, 0, mod_shift);
                    }
                    if let Some(offset) = self.select_focus_scroll() {
                        commands.push(Command::Iced(
                            scrollable::scroll_to(
                                self.scrollable_id.clone(),
                                AbsoluteOffset {
                                    x: Some(offset.x),
                                    y: Some(offset.y),
                                },
                            )
                            .into(),
                        ));
                    }
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::ItemUp => {
                self.dehighlight_all();
                if let Some(edit_location) = &mut self.edit_location {
                    edit_location.select(false);
                } else if self.gallery {
                    commands.append(&mut self.update(Message::GalleryPrevious, modifiers));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_first_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select first item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }

                        //TODO: Shift modifier should select items in between
                        // Try to select item in last row
                        if !row
                            .checked_sub(1)
                            .is_some_and(|row| self.select_position(row, col, mod_shift))
                        {
                            // Ensure current item is still selected if there are no other items
                            self.select_position(row, col, mod_shift);
                        }
                    } else {
                        // Select first item
                        //TODO: select first in scroll
                        self.select_position(0, 0, mod_shift);
                    }
                    if let Some(offset) = self.select_focus_scroll() {
                        commands.push(Command::Iced(
                            scrollable::scroll_to(
                                self.scrollable_id.clone(),
                                AbsoluteOffset {
                                    x: Some(offset.x),
                                    y: Some(offset.y),
                                },
                            )
                            .into(),
                        ));
                    }
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::Location(location) => {
                // Navigation from a favorite still opens a file favorite.
                open_file_destination = matches!(location, Location::Path(..));
                cd = Some(location);
            }
            Message::StorageMetadata(id, metadata) => {
                if self.storage_metadata.complete(id) {
                    if !metadata.is_empty() {
                        self.invalidate_listing_order();
                    }
                    let mut metadata: BTreeMap<_, _> = metadata.into_iter().collect();
                    let mut replaced_selection = false;
                    for item in self.items_opt.iter_mut().flatten() {
                        if let Some(path) = item.path_opt()
                            && let Some(replacement) = metadata.remove(path)
                            && let ItemMetadata::Path {
                                metadata,
                                link_metadata,
                                children_opt,
                                ..
                            } = &mut item.metadata
                        {
                            if let Some(path) =
                                item.location_opt.as_ref().and_then(Location::path_opt)
                                && item.state.selected
                                && link_metadata.is_none()
                                && !SourceGuard::new(path.clone(), metadata)
                                    .matches_metadata(&replacement)
                            {
                                item.state.selected = false;
                                item.state.cut = false;
                                replaced_selection = true;
                            }
                            let changed = PreviewRevision::from_metadata(metadata)
                                != PreviewRevision::from_metadata(&replacement);
                            *metadata = replacement;
                            if changed {
                                *children_opt = None;
                                item.state.directory_count_attempted = false;
                                item.reset_automatic_preview(self.config.icon_sizes);
                            }
                        }
                    }
                    if replaced_selection {
                        self.select_range = None;
                        self.drag_paths = None;
                    }
                    commands.extend(self.trigger_async_decode());
                    commands.push(Command::Iced(self.refresh_metadata(Vec::new()).into()));
                }
            }
            Message::StorageLocationResolved(id, outcome, history_index) => {
                if self.storage_navigation.complete(id) {
                    navigation_outcome = outcome;
                    history_i_opt = history_index;
                }
            }
            Message::LocationUp => {
                // Sets location to the path's parent
                // Does nothing if path is root or location is Trash
                if let Location::Path(ref path) = self.location
                    && let Some(parent) = path.parent()
                {
                    cd = Some(Location::Path(parent.to_owned()));
                }
            }
            Message::Open(path_opt) => {
                match path_opt {
                    Some(path) => {
                        open_file_destination = true;
                        cd = Some(Location::Path(path));
                    }
                    // Open selected items
                    None => {
                        enum ResolveResult {
                            Open(Option<PathBuf>),
                            OpenInTab(Option<PathBuf>),
                            OpenTrash,
                            OpenProperties,
                            Cd(Location),
                            Skip,
                        }
                        fn resolve_item(
                            item: &Item,
                            mode: &Mode,
                            is_only_one_selected: bool,
                        ) -> ResolveResult {
                            if !item.state.selected {
                                return ResolveResult::Skip;
                            }

                            let location = match &item.location_opt {
                                Some(l) => l,
                                None => return ResolveResult::OpenProperties,
                            };

                            let path_opt = location.path_opt();

                            if item.metadata.is_dir() {
                                match mode {
                                    Mode::App => {
                                        if is_only_one_selected {
                                            ResolveResult::Cd(location.clone())
                                        } else {
                                            ResolveResult::OpenInTab(path_opt.cloned())
                                        }
                                    }
                                    Mode::Desktop => match location {
                                        Location::Trash => ResolveResult::OpenTrash,
                                        _ => ResolveResult::Open(path_opt.cloned()),
                                    },
                                    Mode::Dialog(_) => {
                                        if is_only_one_selected {
                                            ResolveResult::Cd(location.clone())
                                        } else {
                                            ResolveResult::Skip
                                        }
                                    }
                                }
                            } else {
                                ResolveResult::Open(path_opt.cloned())
                            }
                        }
                        let mut open_files = Vec::new();
                        if let Some(items) = self.items_opt.as_ref() {
                            let selected_count = items.iter().filter(|i| i.state.selected).count();

                            for item in items.iter() {
                                match resolve_item(item, &self.mode, selected_count == 1) {
                                    ResolveResult::Open(Some(p)) => open_files.push(p),
                                    ResolveResult::OpenInTab(Some(p)) => {
                                        commands.push(Command::OpenInNewTab(p))
                                    }
                                    ResolveResult::Cd(loc) => cd = Some(loc),
                                    ResolveResult::OpenTrash => commands.push(Command::OpenTrash),
                                    ResolveResult::OpenProperties => {} //TODO: open properties?
                                    _ => {}
                                }
                            }
                        }
                        if !open_files.is_empty() {
                            commands.push(Command::OpenFile(open_files));
                        }
                    }
                }
            }
            Message::Reload => {
                //TODO: support keeping selected locations without paths
                let selected_paths = self
                    .selected_locations()
                    .into_iter()
                    .filter_map(Location::into_path_opt)
                    .collect();
                let location = self.location.clone();
                self.change_location(&location, None);
                commands.push(Command::ChangeLocation(
                    self.title(),
                    location,
                    Some(selected_paths),
                ));
            }
            Message::RightClick(_point_opt, click_i_opt) => {
                let click_i_opt = click_i_opt.filter(|&index| self.filter_allows_index(index));
                if mod_ctrl || mod_shift {
                    self.update(Message::Click(click_i_opt), modifiers);
                }
                self.drag_paths = None;
                if let Some(ref mut items) = self.items_opt
                    && !click_i_opt
                        .is_some_and(|click_i| items.get(click_i).is_some_and(|x| x.state.selected))
                {
                    // If item not selected, clear selection on other items
                    for (i, item) in items.iter_mut().enumerate() {
                        item.state.selected = Some(i) == click_i_opt;
                    }
                }
                //TODO: hack for clearing selecting when right clicking empty space
                self.last_right_click = click_i_opt;
            }
            Message::MiddleClick(click_i) => {
                if !self.filter_allows_index(click_i) {
                    return commands;
                }
                self.drag_paths = None;
                if mod_ctrl || mod_shift {
                    self.update(Message::Click(Some(click_i)), modifiers);
                    self.drag_paths = None;
                } else {
                    if let Some(ref mut items) = self.items_opt {
                        for (i, item) in items.iter_mut().enumerate() {
                            item.state.selected = i == click_i;
                        }
                        self.select_range = Some((click_i, click_i));
                    }
                    if let Some(clicked_item) =
                        self.items_opt.as_ref().and_then(|items| items.get(click_i))
                    {
                        if let Some(path) = clicked_item.path_opt() {
                            if clicked_item.metadata.is_dir() {
                                //cd = Some(Location::Path(path.clone()));
                                commands.push(Command::OpenInNewTab(path.clone()));
                            } else {
                                commands.push(Command::OpenFile(vec![path.clone()]));
                            }
                        } else {
                            log::warn!("no path for item {clicked_item:?}");
                        }
                    } else {
                        log::warn!("no item for click index {click_i:?}");
                    }
                }
            }
            Message::HighlightDeactivate(i) => {
                if let Some(item) = self.items_opt.as_mut().and_then(|f| f.get_mut(i)) {
                    item.state.highlighted = false;
                }
            }
            Message::HighlightActivate(i) => {
                if let Some(item) = self.items_opt.as_mut().and_then(|f| f.get_mut(i)) {
                    item.state.highlighted = true;
                }
            }
            Message::Resize(viewport) => {
                // Scroll to ensure focused item still in view
                if self.pending_scroll_anchor.is_none()
                    && self.viewport_opt.map(|v| v.size()) != Some(viewport.size())
                    && let Some(offset) = self.select_focus_scroll()
                {
                    commands.push(Command::Iced(
                        scrollable::scroll_to(
                            self.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(offset.x),
                                y: Some(offset.y),
                            },
                        )
                        .into(),
                    ));
                }

                self.viewport_opt = Some(viewport);
            }
            Message::Scroll(viewport) => {
                let offset = viewport.absolute_offset();
                if offset.y > 0.0 && self.search.is_some() {
                    self.pending_scroll_anchor = None;
                }
                self.scroll_opt = Some(offset);
            }
            Message::ScrollTab(scroll_speed) => {
                commands.push(Command::Iced(
                    scrollable::scroll_by(
                        self.scrollable_id.clone(),
                        AbsoluteOffset {
                            x: 0.0,
                            y: scroll_speed,
                        },
                    )
                    .into(),
                ));
            }
            Message::ScrollToFocused => {
                if let Some(offset) = self.select_focus_scroll() {
                    commands.push(Command::Iced(
                        scrollable::scroll_to(
                            self.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(offset.x),
                                y: Some(offset.y),
                            },
                        )
                        .into(),
                    ));
                }
            }
            Message::RestoreScrollAnchor => {
                if let Some(anchor) = self.pending_scroll_anchor.take()
                    && let Some(offset) = self.scroll_anchor_offset(&anchor)
                {
                    self.scroll_opt = Some(offset);
                    commands.push(Command::Iced(
                        scrollable::scroll_to(
                            self.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(offset.x),
                                y: Some(offset.y),
                            },
                        )
                        .into(),
                    ));
                }
            }
            Message::FolderFilterActivate => {
                if self.can_filter_folder() {
                    if self.folder_filter.is_none() {
                        self.folder_filter = Some(FolderFilter {
                            query: String::new(),
                            matching: None,
                            original_anchor: self.capture_scroll_anchor(),
                        });
                    }
                    commands.push(Command::Iced(
                        widget::text_input::focus(self.folder_filter_id.clone()).into(),
                    ));
                }
            }
            Message::FolderFilterInput(query) => {
                if let Some(filter) = &mut self.folder_filter
                    && filter.query != query
                {
                    filter.query = query;
                    if let Some(items) = &mut self.items_opt {
                        filter.apply(items, self.config.show_hidden);
                    }
                    if self
                        .select_focus
                        .is_some_and(|index| !self.filter_allows_index(index))
                    {
                        self.select_focus = None;
                    }
                    self.select_range = None;
                    self.clicked = None;
                    self.last_right_click = None;
                    self.invalidate_visible_order();
                    self.scroll_opt = None;
                }
            }
            Message::FolderFilterClear => {
                if let Some(filter) = self.folder_filter.take() {
                    self.invalidate_visible_order();
                    self.scroll_opt = None;
                    self.restore_scroll_anchor(filter.original_anchor);
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::SearchResults(update) => self.apply_search_update(&update),
            Message::SearchRow(key, interaction) => {
                if let Some(index) = self.current_search_row(&key) {
                    return self.update(interaction.message(index), modifiers);
                }
            }
            Message::SearchSubmit => {
                if let Some(search) = &self.search
                    && search.phase != SearchPhase::Idle
                    && (search.phase != SearchPhase::Scanning || !search.run.immediate)
                {
                    self.restart_search(search.run.order, None, 1, true);
                }
            }
            Message::SearchOptions(expanded) => {
                if let Some(search) = &mut self.search {
                    search.options_open = expanded;
                }
            }
            Message::SearchDirectRetry => {
                if let Some(search) = &self.search
                    && search.phase != SearchPhase::Idle
                {
                    self.restart_search(search.run.order, None, 1, true);
                    if let Some(search) = &mut self.search {
                        search.run.force_direct = true;
                    }
                }
            }
            Message::SearchStop => {
                if let Some(search) = &mut self.search
                    && search.phase == SearchPhase::Scanning
                {
                    search.run.cancel();
                    search.phase = SearchPhase::Stopped;
                    log::trace!("search stopped generation={}", search.run.generation);
                }
            }
            Message::SearchSort(order) => {
                if self
                    .search
                    .as_ref()
                    .is_some_and(|search| search.run.order != order)
                {
                    self.saved_search_id = None;
                    self.restart_search(order, None, 1, true);
                }
            }
            Message::SearchFilter(filter) => {
                if let Some(search) = &self.search
                    && search.run.filter != filter
                {
                    self.saved_search_id = None;
                    self.restart_search(search.run.order, None, 1, true);
                    if let Some(search) = &mut self.search {
                        search.run.filter = filter;
                    }
                }
            }
            Message::SearchTraversal(traversal) => {
                if let Some(search) = &self.search
                    && search.run.traversal != traversal
                {
                    self.saved_search_id = None;
                    self.restart_search(search.run.order, None, 1, true);
                    if let Some(search) = &mut self.search {
                        search.run.traversal = traversal;
                    }
                }
            }
            Message::SearchMore => {
                if let Some(search) = &self.search
                    && matches!(search.phase, SearchPhase::Complete | SearchPhase::Partial)
                    && search.has_more
                    && let Some(cursor) = search.rows.last().cloned()
                {
                    self.restart_search(search.run.order, Some(cursor), search.page + 1, true);
                }
            }
            Message::SelectAll => {
                self.select_all();
                if self.select_focus.take().is_some() {
                    // Unfocus currently focused button
                    commands.push(Command::Iced(
                        widget::button::focus(widget::Id::unique()).into(),
                    ));
                }
            }
            Message::SelectFirst => {
                if self.select_position(0, 0, mod_shift) {
                    if let Some(offset) = self.select_focus_scroll() {
                        commands.push(Command::Iced(
                            scrollable::scroll_to(
                                self.scrollable_id.clone(),
                                AbsoluteOffset {
                                    x: Some(offset.x),
                                    y: Some(offset.y),
                                },
                            )
                            .into(),
                        ));
                    }
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::SelectLast => {
                if let Some(ref items) = self.items_opt
                    && let Some(last_pos) = items
                        .iter()
                        .filter_map(|item| item.state.pos_opt.get())
                        .max()
                    && self.select_position(last_pos.0, last_pos.1, mod_shift)
                {
                    if let Some(offset) = self.select_focus_scroll() {
                        commands.push(Command::Iced(
                            scrollable::scroll_to(
                                self.scrollable_id.clone(),
                                AbsoluteOffset {
                                    x: Some(offset.x),
                                    y: Some(offset.y),
                                },
                            )
                            .into(),
                        ));
                    }
                    if let Some(id) = self.select_focus_id() {
                        commands.push(Command::Iced(widget::button::focus(id).into()));
                    }
                }
            }
            Message::SetOpenWith(mime, id) => {
                commands.push(Command::SetOpenWith(mime, id));
            }
            Message::SetPermissions(path, mode) => {
                commands.push(Command::SetPermissions(path, mode));
            }
            Message::ShiftPermissions(path_mode_opt, shift, bits) => match path_mode_opt {
                Some((path, mode)) => commands.push(Command::SetPermissions(
                    path,
                    set_mode_part(mode, shift, bits),
                )),
                // Shift permissions on all selected items
                None => {
                    let mut permissions = Vec::new();
                    for item in self.items_opt().map_or(Vec::new(), |items| {
                        items.iter().filter(|item| item.state.selected).collect()
                    }) {
                        #[cfg(unix)]
                        if let (Some(path), Some(mode)) = (
                            item.path_opt(),
                            item.file_metadata().map(|metadata| metadata.mode()),
                        ) {
                            permissions.push((path.clone(), set_mode_part(mode, shift, bits)));
                        }
                    }
                    commands.push(Command::SetMultiplePermissions(permissions));
                }
            },
            Message::SetSort(heading_option, dir) => {
                if !matches!(self.location, Location::Search(..)) {
                    self.sort_name = heading_option;
                    self.sort_direction = dir;
                    if !matches!(self.location, Location::Desktop(..)) {
                        commands.push(Command::SetSort(
                            self.location.to_string(),
                            heading_option,
                            self.sort_direction,
                        ));
                    }
                }
            }
            Message::TabComplete(path, completions) => {
                if let Some(edit_location) = &mut self.edit_location
                    && edit_location.location.path_opt() == Some(&path)
                {
                    edit_location.completions = Some(completions);
                    commands.push(Command::Iced(
                        widget::text_input::focus(self.edit_location_id.clone()).into(),
                    ));
                }
            }
            Message::Thumbnail(id, path, source, thumbnail) => {
                if let Some(ref mut items) = self.items_opt {
                    let location = Location::Path(path);
                    for item in items.iter_mut() {
                        if item.state.button_id == id
                            && item.location_opt.as_ref() == Some(&location)
                            && match &item.metadata {
                                ItemMetadata::Path { metadata, .. } => {
                                    source == Some(PreviewRevision::from_metadata(metadata))
                                }
                                _ => source.is_none(),
                            }
                        {
                            let handle_opt = match &thumbnail {
                                ItemThumbnail::NotImage => None,
                                ItemThumbnail::Image(handle, _) => Some(widget::icon::Handle::new(
                                    false,
                                    widget::icon::Data::Image(handle.clone()),
                                )),
                                ItemThumbnail::Svg(handle) => Some(widget::icon::Handle::new(
                                    false,
                                    widget::icon::Data::Svg(handle.clone()),
                                )),
                                //TODO: text thumbnails?
                                ItemThumbnail::Text(_text) => None,
                            };
                            if let Some(handle) = handle_opt {
                                item.icon_handle_grid.clone_from(&handle);
                                item.icon_handle_list.clone_from(&handle);
                                item.icon_handle_list_condensed = handle;
                            }
                            if item.mime.type_() == mime::IMAGE
                                && let ItemThumbnail::Image(_, dimensions) = &thumbnail
                            {
                                item.image_dimensions = *dimensions;
                            }
                            item.thumbnail_opt = Some(thumbnail);
                            break;
                        }
                    }
                }
                if self
                    .gallery_item()
                    .is_some_and(|item| item.state.button_id == id)
                {
                    commands.extend(self.trigger_async_decode());
                }
            }
            Message::ImageDecodeFailed(path, generation) => {
                if self.gallery
                    && self
                        .gallery_source
                        .as_ref()
                        .is_some_and(|(current, _)| *current == path)
                {
                    self.large_image_manager.fail_if_current(path, generation);
                }
            }
            Message::ImageDecoded(path, width, height, pixels, display_size, generation) => {
                if self.gallery
                    && self
                        .gallery_source
                        .as_ref()
                        .is_some_and(|(current, revision)| {
                            *current == path
                                && self.gallery_item().and_then(Self::gallery_revision)
                                    == Some(*revision)
                        })
                {
                    let handle = widget::image::Handle::from_rgba(width, height, pixels);
                    self.large_image_manager.store_decoded_with_generation(
                        path,
                        handle,
                        display_size,
                        generation,
                    );
                }
            }
            Message::ToggleSort(heading_option) => {
                if !matches!(self.location, Location::Search(..)) {
                    let heading_sort = if self.sort_name == heading_option {
                        !self.sort_direction
                    } else {
                        // Default modified to descending, and others to ascending.
                        heading_option != HeadingOptions::Modified
                    };

                    if !matches!(self.location, Location::Desktop(..)) {
                        commands.push(Command::SetSort(
                            self.location.to_string(),
                            heading_option,
                            heading_sort,
                        ));
                    }

                    self.sort_direction = heading_sort;
                    self.sort_name = heading_option;
                }
            }
            Message::Drop(Some((to, mut from))) => {
                self.dnd_hovered = None;
                match to {
                    Location::Desktop(to, ..)
                    | Location::Path(to)
                    | Location::Network(_, _, Some(to)) => {
                        // Direct entries were already in the destination before the drag.
                        // Aliases and the remaining transfer guards are handled by the operation.
                        from.paths
                            .retain(|path| path.parent() != Some(to.as_path()));
                        if from.paths.is_empty() {
                            return commands;
                        }
                        commands.push(Command::DropFiles(to, from));
                    }
                    Location::Trash if matches!(from.kind, ClipboardKind::Cut { .. }) => {
                        commands.push(Command::Delete(from.paths));
                    }
                    _ => {
                        log::warn!("{:?} to {:?} is not supported.", from.kind, to);
                    }
                }
            }
            Message::Drop(None) => {
                self.dnd_hovered = None;
            }
            Message::DndHover(loc) => {
                if self
                    .dnd_hovered
                    .as_ref()
                    .is_some_and(|(l, i)| *l == loc && i.elapsed() > HOVER_DURATION)
                {
                    cd = Some(loc);
                }
            }
            Message::DndEnter(loc) => {
                self.dnd_hovered = Some((loc.clone(), Instant::now()));
                if loc != self.location {
                    commands.push(Command::Iced(
                        cosmic::Task::future(async move {
                            tokio::time::sleep(HOVER_DURATION).await;
                            Message::DndHover(loc)
                        })
                        .into(),
                    ));
                }
            }
            Message::DndLeave(loc) => {
                if Some(&loc) == self.dnd_hovered.as_ref().map(|(l, _)| l) {
                    self.dnd_hovered = None;
                }
            }
            Message::WindowDrag => {
                commands.push(Command::WindowDrag);
            }
            Message::WindowToggleMaximize => {
                commands.push(Command::WindowToggleMaximize);
            }
            Message::ZoomIn => {
                commands.push(Command::Action(Action::ZoomIn));
            }
            Message::ZoomOut => {
                commands.push(Command::Action(Action::ZoomOut));
            }
            Message::DirectorySize(path, dir_size) => {
                let location = Location::Path(path);
                if let Some(ref mut item) = self.parent_item_opt
                    && item.location_opt.as_ref() == Some(&location)
                {
                    item.dir_size.clone_from(&dir_size);
                }
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        if item.location_opt.as_ref() == Some(&location) {
                            item.dir_size = dir_size;
                            break;
                        }
                    }
                }
            }
            Message::DirectoryChildren(id, path, children) => {
                let mut updated = false;
                if let Some(item) = self.items_opt.as_mut().and_then(|items| {
                    items
                        .iter_mut()
                        .find(|item| item.state.button_id == id && item.path_opt() == Some(&path))
                }) {
                    item.state.directory_count_attempted = true;
                    match &mut item.metadata {
                        ItemMetadata::Path { children_opt, .. } => {
                            *children_opt = children;
                            updated = children.is_some();
                        }
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath { children_opt, .. } => {
                            *children_opt = children;
                            updated = children.is_some();
                        }
                        _ => {}
                    }
                }
                if updated && self.sort_name == HeadingOptions::Size {
                    self.invalidate_listing_order();
                }
            }
            Message::Checksums(path, checksum_state) => {
                let location = Location::Path(path);
                if let Some(ref mut item) = self.parent_item_opt
                    && item.location_opt.as_ref() == Some(&location)
                {
                    item.state.checksums = checksum_state.clone();
                }
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        if item.location_opt.as_ref() == Some(&location) {
                            item.state.checksums = checksum_state;
                            break;
                        }
                    }
                }
            }
            Message::CalculateChecksums(path) => {
                let location = Location::Path(path.clone());
                if let Some(ref mut item) = self.parent_item_opt
                    && item.location_opt.as_ref() == Some(&location)
                {
                    item.state.checksums = ChecksumState::Calculating;
                }
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        if item.location_opt.as_ref() == Some(&location) {
                            item.state.checksums = ChecksumState::Calculating;
                            break;
                        }
                    }
                }
                commands.push(Command::Iced(
                    cosmic::Task::future(async move {
                        match calculate_checksums(&path).await {
                            Ok(checksums) => {
                                Message::Checksums(path, ChecksumState::Calculated(checksums))
                            }
                            Err(err) => Message::Checksums(path, ChecksumState::Error(err)),
                        }
                    })
                    .into(),
                ));
            }
            Message::CopyChecksum(value) => {
                commands.push(Command::Iced(cosmic::iced::clipboard::write(value).into()));
            }
        }

        // Scroll to top if needed
        if self.scroll_opt.is_none() {
            let offset = AbsoluteOffset { x: 0.0, y: 0.0 };
            self.scroll_opt = Some(offset);
            commands.push(Command::Iced(
                scrollable::scroll_to(
                    self.scrollable_id.clone(),
                    AbsoluteOffset {
                        x: Some(0.0),
                        y: Some(0.0),
                    },
                )
                .into(),
            ));
        }

        if let Some(location) = cd {
            // Search is scoped to an already chosen location and has its own
            // worker. Virtual locations also require no path classification.
            if !matches!(location, Location::Search(..))
                && (location.path_opt().is_some() || matches!(location, Location::Network(..)))
            {
                let desktop = matches!(self.mode, Mode::Desktop);
                commands.push(self.queue_storage_navigation(
                    location.clone(),
                    history_i_opt,
                    move || resolve_navigation(location, open_file_destination, desktop),
                ));
            } else {
                self.storage_navigation.cancel();
                navigation_outcome = Some(NavigationOutcome::Browse(location, None));
            }
        }

        match navigation_outcome {
            Some(NavigationOutcome::Open(path)) => commands.push(Command::OpenFile(vec![path])),
            Some(NavigationOutcome::Browse(Location::Trash, _))
                if matches!(self.mode, Mode::Desktop) =>
            {
                commands.push(Command::OpenTrash);
            }
            Some(NavigationOutcome::Browse(location, selected))
                if !matches!(self.mode, Mode::Desktop)
                    && (location != self.location || selected.is_some()) =>
            {
                let selected_paths = selected
                    .or_else(|| self.location.path_opt().cloned())
                    .map(|path| vec![path]);
                self.change_location(&location, history_i_opt);
                commands.push(Command::ChangeLocation(
                    self.title(),
                    location,
                    selected_paths,
                ));
            }
            _ => {}
        }

        commands
    }

    pub(crate) const fn sort_options(&self) -> (HeadingOptions, bool, bool) {
        match &self.search {
            Some(search) if matches!(search.run.order, SearchOrder::Modified) => {
                (HeadingOptions::Modified, false, false)
            }
            Some(_) => (HeadingOptions::Name, true, false),
            None => (
                self.sort_name,
                self.sort_direction,
                self.config.folders_first,
            ),
        }
    }

    fn sorted_indices(&self) -> Option<Arc<[usize]>> {
        let sort = self.sort_options();
        if let Some(cached) = self.sorted_items.borrow().as_ref()
            && cached.sort == sort
        {
            return Some(cached.indices.clone());
        }

        let started = Instant::now();
        let indices: Arc<[usize]> = self
            .sort_items()?
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        log::trace!(
            "listing phase=sort items={} view_us={}",
            indices.len(),
            started.elapsed().as_micros()
        );
        self.sorted_items.replace(Some(SortedItems {
            sort,
            indices: indices.clone(),
        }));
        Some(indices)
    }

    fn visible_indices(&self) -> Option<Arc<[usize]>> {
        let sorted = self.sorted_indices()?;
        let show_hidden = self.config.show_hidden;
        if let Some(cached) = self.visible_items.borrow().as_ref()
            && Arc::ptr_eq(&cached.sorted, &sorted)
            && cached.show_hidden == show_hidden
        {
            return Some(cached.indices.clone());
        }

        let items = self.items_opt.as_ref()?;
        let indices: Arc<[usize]> = sorted
            .iter()
            .copied()
            .filter(|index| {
                let item = &items[*index];
                (show_hidden || !item.hidden) && self.item_matches_filter(item)
            })
            .collect();

        self.visible_items.replace(Some(VisibleItems {
            sorted,
            show_hidden,
            indices: indices.clone(),
        }));
        Some(indices)
    }

    fn column_sort(&self) -> Option<Vec<(usize, &Item)>> {
        let items = self.items_opt.as_ref()?;
        let order = self.visible_indices()?;
        Some(order.iter().map(|&index| (index, &items[index])).collect())
    }

    fn place_items(&self, layout: ItemLayout, order: &Arc<[usize]>, items: &[Item]) {
        if let Some(cached) = self.placed_items.borrow().as_ref()
            && cached.layout == layout
            && Arc::ptr_eq(&cached.order, order)
        {
            return;
        }

        let started = Instant::now();
        for item in items {
            item.state.pos_opt.set(None);
            item.state.rect_opt.set(None);
        }
        for (position, &index) in order.iter().enumerate() {
            let (row, col) = layout.position(position);
            let item = &items[index];
            item.state.pos_opt.set(Some((row, col)));
            item.state.rect_opt.set(Some(layout.rect(row, col)));
        }
        self.placed_items.replace(Some(PlacedItems {
            order: order.clone(),
            layout,
        }));
        self.preview_layout_revision
            .set(self.preview_layout_revision.get().wrapping_add(1));
        log::trace!(
            "listing phase=geometry items={} view_us={}",
            order.len(),
            started.elapsed().as_micros()
        );
    }

    pub(crate) fn capture_scroll_anchor(&self) -> Option<ScrollAnchor> {
        let scroll = self.scroll_opt?.y;
        if scroll <= 0.0 {
            return None;
        }
        let placed = self.placed_items.borrow();
        let placed = placed.as_ref()?;
        let items = self.items_opt.as_ref()?;
        let first = placed.order.partition_point(|&index| {
            items[index]
                .state
                .rect_opt
                .get()
                .is_some_and(|rect| rect.y + rect.height <= scroll)
        });
        let item = items.get(*placed.order.get(first)?)?;
        let rect = item.state.rect_opt.get()?;
        let path = item.path_opt()?.clone();
        let metadata = item.metadata.path_entry_metadata()?;
        #[cfg(not(unix))]
        metadata.created().ok()?;
        Some(ScrollAnchor {
            item: SourceGuard::new(path, metadata),
            offset_in_row: scroll - rect.y,
        })
    }

    pub(crate) fn restore_scroll_anchor(&mut self, anchor: Option<ScrollAnchor>) {
        self.pending_scroll_anchor = anchor;
    }

    fn scroll_anchor_offset(&self, anchor: &ScrollAnchor) -> Option<AbsoluteOffset> {
        let placed = self.placed_items.borrow();
        let placed = placed.as_ref()?;
        let items = self.items_opt.as_ref()?;
        let item = placed
            .order
            .iter()
            .map(|&index| &items[index])
            .find(|item| {
                item.path_opt()
                    .is_some_and(|path| path == anchor.item.path())
                    && item
                        .metadata
                        .path_entry_metadata()
                        .is_some_and(|metadata| anchor.item.matches_metadata(metadata))
            })?;
        let rect = item.state.rect_opt.get()?;
        let viewport = self.item_view_size_opt.get()?.height;
        let content = placed
            .layout
            .content_height(placed.layout.rows(placed.order.len()));
        Some(AbsoluteOffset {
            x: 0.0,
            y: (rect.y + anchor.offset_in_row).clamp(0.0, (content - viewport).max(0.0)),
        })
    }

    pub(crate) fn viewport_item_indices(&self) -> Vec<usize> {
        let placed = self.placed_items.borrow();
        let Some(PlacedItems { order, layout }) = placed.as_ref() else {
            return Vec::new();
        };
        let rows = layout.viewport_rows(
            self.scroll_opt.map_or(0.0, |offset| offset.y),
            self.size_opt.get().map_or(0.0, |size| size.height),
            layout.rows(order.len()),
        );
        match *layout {
            ItemLayout::List { .. } => order[rows].to_vec(),
            ItemLayout::Grid {
                columns,
                desktop_rows: None,
                ..
            } => {
                let first = rows.start * columns;
                let end = (rows.end * columns).min(order.len());
                order[first..end].to_vec()
            }
            ItemLayout::Grid {
                desktop_rows: Some(_),
                ..
            } => order
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(position, index)| {
                    rows.contains(&layout.position(position).0).then_some(index)
                })
                .collect(),
        }
    }

    fn sort_items(&self) -> Option<Vec<(usize, &Item)>> {
        let check_reverse = |ord: Ordering, sort: bool| {
            if sort { ord } else { ord.reverse() }
        };
        let mut items: Vec<_> = self.items_opt.as_ref()?.iter().enumerate().collect();
        if self.search.is_some() {
            return Some(items);
        }
        let (sort_name, sort_direction, folders_first) = self.sort_options();
        match sort_name {
            HeadingOptions::Size => {
                items.sort_by(|a, b| {
                    // entries take precedence over size
                    let get_size = |x: &Item| match &x.metadata {
                        ItemMetadata::Path {
                            metadata,
                            children_opt,
                            ..
                        } => {
                            if metadata.is_dir() {
                                (true, children_opt.unwrap_or_default() as u64)
                            } else {
                                (false, metadata.len())
                            }
                        }
                        ItemMetadata::Trash { size, .. } => match size {
                            TrashItemSize::Entries(entries) => (true, *entries as u64),
                            TrashItemSize::Bytes(bytes) => (false, *bytes),
                        },
                        ItemMetadata::SimpleDir { entries } => (true, *entries),
                        ItemMetadata::SimpleFile { size } => (false, *size),
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath {
                            size_opt,
                            children_opt,
                            is_dir,
                            ..
                        } => {
                            if *is_dir {
                                (true, children_opt.unwrap_or_default() as u64)
                            } else {
                                (false, size_opt.unwrap_or_default())
                            }
                        }
                    };
                    let (a_is_entry, a_size) = get_size(a.1);
                    let (b_is_entry, b_size) = get_size(b.1);

                    //TODO: use folders_first?
                    match (a_is_entry, b_is_entry) {
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        _ => check_reverse(a_size.cmp(&b_size), sort_direction),
                    }
                });
            }
            HeadingOptions::Name => items.sort_by(|a, b| {
                if folders_first {
                    match (a.1.metadata.is_dir(), b.1.metadata.is_dir()) {
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        _ => check_reverse(
                            LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name),
                            sort_direction,
                        ),
                    }
                } else {
                    check_reverse(
                        LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name),
                        sort_direction,
                    )
                }
            }),
            HeadingOptions::Modified => {
                items.sort_by(|a, b| {
                    let a_modified = a.1.metadata.modified();
                    let b_modified = b.1.metadata.modified();
                    if folders_first {
                        match (a.1.metadata.is_dir(), b.1.metadata.is_dir()) {
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            _ => check_reverse(a_modified.cmp(&b_modified), sort_direction),
                        }
                    } else {
                        check_reverse(a_modified.cmp(&b_modified), sort_direction)
                    }
                });
            }
            HeadingOptions::TrashedOn => {
                let time_deleted = |x: &Item| match &x.metadata {
                    ItemMetadata::Trash { entry, .. } => entry.time_deleted,
                    _ => None,
                };

                items.sort_by(|a, b| {
                    let a_time_deleted = time_deleted(a.1);
                    let b_time_deleted = time_deleted(b.1);
                    if folders_first {
                        match (a.1.metadata.is_dir(), b.1.metadata.is_dir()) {
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            _ => check_reverse(a_time_deleted.cmp(&b_time_deleted), sort_direction),
                        }
                    } else {
                        check_reverse(b_time_deleted.cmp(&a_time_deleted), sort_direction)
                    }
                });
            }
        }
        Some(items)
    }

    fn dnd_dest<'a>(
        &self,
        location: &Location,
        element: impl Into<Element<'a, Message>>,
    ) -> Element<'a, Message> {
        let location1 = location.clone();
        let location2 = location.clone();
        let location3 = location.clone();
        let is_dnd_hovered = self.dnd_hovered.as_ref().map(|(l, _)| l) == Some(location);
        let mut container = widget::container(
            DndDestination::for_data::<ClipboardPaste>(element, move |data, action| {
                if let Some(mut data) = data {
                    if action == DndAction::Copy {
                        Message::Drop(Some((location1.clone(), data)))
                    } else if action == DndAction::Move {
                        data.kind = ClipboardKind::Cut { is_dnd: true };
                        Message::Drop(Some((location1.clone(), data)))
                    } else {
                        log::warn!("unsupported action: {action:?}");
                        Message::Drop(None)
                    }
                } else {
                    Message::Drop(None)
                }
            })
            .on_enter(move |_, _, _| Message::DndEnter(location2.clone()))
            .on_leave(move || Message::DndLeave(location3.clone())),
        );
        // Desktop will not show DnD indicator
        if is_dnd_hovered && !matches!(self.mode, Mode::Desktop) {
            container = container.style(|t| {
                let mut a = widget::container::Style::default();
                let t = t.cosmic();
                // todo use theme drop target color
                let mut bg = t.accent_color();
                bg.alpha = 0.2;
                a.background = Some(Color::from(bg).into());
                a.border = Border {
                    color: t.accent_color().into(),
                    width: 1.0,
                    radius: t.radius_s().into(),
                };
                a
            });
        }
        container.into()
    }

    pub fn gallery_view(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xs, space_s, ..
        } = theme::spacing();
        let item = self.gallery_item();
        let name = item.map(|item| item.display_name.as_str());
        let mut status = None;
        let mut preview: Option<Element<'_, Message>> = None;

        if let Some(item) = item {
            match item.thumbnail_opt.as_ref() {
                Some(ItemThumbnail::Image(thumbnail, _)) => {
                    let mut handle = thumbnail;
                    if let Some((path, revision)) = &self.gallery_source
                        && item.path_opt() == Some(path)
                        && Self::gallery_revision(item) == Some(*revision)
                    {
                        if let Some(decoded) = self.large_image_manager.get_decoded(path) {
                            handle = decoded;
                        }
                        if self.large_image_manager.get_error(path).is_some() {
                            status = Some(fl!("gallery-preview-thumbnail-only"));
                        } else if self.large_image_manager.is_decoding(path) {
                            status = Some(fl!("gallery-preview-loading-detail"));
                        }
                    } else {
                        status = Some(fl!("gallery-preview-thumbnail"));
                    }
                    preview = Some(crate::load_image::loaded_image(handle.clone()).into());
                }
                Some(ItemThumbnail::Svg(handle)) => {
                    preview = Some(
                        widget::svg(handle.clone())
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into(),
                    );
                }
                Some(ItemThumbnail::Text(text)) => {
                    preview = Some(
                        widget::text_editor::text_editor(text)
                            .padding(space_xs)
                            .style(text_editor_class)
                            .into(),
                    );
                }
                Some(ItemThumbnail::NotImage) if item.can_gallery() => {
                    status = Some(fl!("gallery-preview-unavailable"));
                }
                None if item.can_gallery()
                    && item.state.allow_automatic_preview
                    && item.path_opt().is_some() =>
                {
                    status = Some(fl!("gallery-preview-loading"));
                }
                _ => status = Some(fl!("gallery-preview-unsupported")),
            }
        } else {
            status = Some(fl!("gallery-preview-missing"));
        }

        let mut body = widget::column::with_capacity(2)
            .spacing(space_xs)
            .align_x(Alignment::Center);
        if let Some(preview) = preview {
            body = body.push(widget::container(preview).center(Length::Fill));
        }
        #[cfg(feature = "a11y")]
        {
            let announcement = fl!(
                "gallery-preview-announcement",
                filename = item.map_or("", |item| item.name.as_str()),
                status = status
                    .clone()
                    .unwrap_or_else(|| fl!("gallery-preview-ready"))
            );
            let indicator: Element<'_, Message> = match status {
                Some(status) => widget::text::body(status).into(),
                None => widget::space::horizontal().height(0.0).into(),
            };
            body = body.push(
                mouse_area::MouseArea::new(indicator)
                    .a11y_status(self.gallery_status_id.clone(), announcement),
            );
        }
        #[cfg(not(feature = "a11y"))]
        if let Some(status) = status {
            body = body.push(widget::text::body(status));
        }
        let body = widget::container(body).center(Length::Fill);

        let mut previous = false;
        let mut next = false;
        let mut past_focus = false;
        if let Some(indices) = self.column_sort() {
            for (index, item) in indices {
                if self.select_focus == Some(index) {
                    past_focus = true;
                } else if item.can_gallery() {
                    if past_focus {
                        next = true;
                        break;
                    }
                    previous = true;
                }
            }
        }

        let header = mouse_area::MouseArea::new(
            widget::row::with_children([
                widget::text::heading(name.unwrap_or_default())
                    .width(Length::Fill)
                    .into(),
                widget::button::standard(fl!("gallery-close"))
                    .id(self.gallery_close_id.clone())
                    .on_press(Message::Gallery(false))
                    .into(),
            ])
            .align_y(Alignment::Center)
            .spacing(space_xs),
        )
        .on_press(|_| Message::WindowDrag)
        .on_double_click(|_| Message::WindowToggleMaximize);
        let navigation = widget::row::with_children([
            widget::space::horizontal().into(),
            widget::button::standard(fl!("gallery-previous"))
                .on_press_maybe(previous.then_some(Message::GalleryPrevious))
                .into(),
            widget::button::standard(fl!("gallery-next"))
                .on_press_maybe(next.then_some(Message::GalleryNext))
                .into(),
            widget::space::horizontal().into(),
        ])
        .spacing(space_xs);
        widget::container(
            widget::column::with_children([header.into(), body.into(), navigation.into()])
                .spacing(space_xs),
        )
        .padding(space_s)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|theme| widget::container::Style {
            background: Some(Color::from(theme.cosmic().bg_color()).into()),
            ..Default::default()
        })
        .into()
    }

    fn list_heading_sort(&self) -> Option<(HeadingOptions, bool)> {
        match self.search.as_ref().map(|search| search.run.order) {
            Some(SearchOrder::Relevance) => None,
            Some(SearchOrder::Name) => Some((HeadingOptions::Name, true)),
            Some(SearchOrder::Modified) if self.location.is_trash() => {
                Some((HeadingOptions::TrashedOn, false))
            }
            Some(SearchOrder::Modified) => Some((HeadingOptions::Modified, false)),
            None => Some((self.sort_name, self.sort_direction)),
        }
    }

    fn place_context_menu<'a>(
        &self,
        menu: widget::ContextMenu<'a, Message>,
    ) -> widget::ContextMenu<'a, Message> {
        // A regular window can host its own menu overlay. Opening a native
        // popup on right-button release can lose the Wayland input grab.
        if matches!(self.mode, Mode::Desktop) {
            menu.window_id(self.window_id.unwrap_or(window::Id::RESERVED))
                .on_surface_action(Message::Surface)
        } else {
            menu.window_id(window::Id::NONE)
        }
    }

    pub fn location_view(&self) -> Element<'_, Message> {
        //TODO: responsiveness is done in a hacky way, potentially move this to a custom widget?
        fn text_width<'a>(
            content: &'a str,
            font: font::Font,
            font_size: f32,
            line_height: f32,
        ) -> f32 {
            let text: text::Text<&'a str, font::Font> = text::Text {
                content,
                bounds: Size::INFINITE,
                size: font_size.into(),
                line_height: text::LineHeight::Absolute(line_height.into()),
                font,
                align_x: text::Alignment::Left,
                align_y: Vertical::Top,
                shaping: text::Shaping::default(),
                wrapping: text::Wrapping::None,
                ellipsize: text::Ellipsize::End(text::EllipsizeHeightLimit::Lines(1)),
            };
            graphics::text::Paragraph::with_text(text)
                .min_bounds()
                .width
        }
        fn text_width_body(content: &str) -> f32 {
            //TODO: should libcosmic set the font when using widget::text::body?
            text_width(content, font::default(), 14.0, 20.0)
        }
        fn text_width_heading(content: &str) -> f32 {
            text_width(content, font::semibold(), 14.0, 20.0)
        }

        let cosmic_theme::Spacing {
            space_xxxs,
            space_xxs,
            space_s,
            space_m,
            ..
        } = theme::spacing();

        let size = self.size_opt.get().unwrap_or(Size::new(0.0, 0.0));

        let mut row = widget::row::with_capacity(5)
            .align_y(Alignment::Center)
            .padding([space_xxxs, 0]);
        let mut w = 0.0;

        let mut prev_button =
            widget::button::custom(widget::icon::from_name("go-previous-symbolic").size(16))
                .padding(space_xxs)
                .class(theme::Button::Icon);
        if self.history_i > 0 && !self.history.is_empty() {
            prev_button = prev_button.on_press(Message::GoPrevious);
        }
        row = row.push(prev_button);
        w += f32::from(space_xxs).mul_add(2.0, 16.0);

        let mut next_button =
            widget::button::custom(widget::icon::from_name("go-next-symbolic").size(16))
                .padding(space_xxs)
                .class(theme::Button::Icon);
        if self.history_i + 1 < self.history.len() {
            next_button = next_button.on_press(Message::GoNext);
        }
        row = row.push(next_button);
        w += f32::from(space_xxs).mul_add(2.0, 16.0);

        row = row.push(widget::space::horizontal().width(Length::Fixed(space_s.into())));
        w += f32::from(space_s);

        let condensed = size.width < LIST_FULL_MIN_WIDTH;
        let heading_item = |name: String, width, column| -> Element<'_, Message> {
            let direction = self
                .list_heading_sort()
                .and_then(|(sort, ascending)| (sort == column).then_some(ascending));
            let sortable = self.search.is_none();
            let mut row = widget::row::with_capacity(2)
                .align_y(Alignment::Center)
                .spacing(space_xxxs)
                .push(
                    widget::text::heading(name.clone())
                        .width(Length::Fill)
                        .align_x(
                            if matches!(
                                column,
                                HeadingOptions::Modified
                                    | HeadingOptions::TrashedOn
                                    | HeadingOptions::Size
                            ) {
                                text::Alignment::Right
                            } else {
                                text::Alignment::Left
                            },
                        ),
                );
            if let Some(ascending) = direction {
                row = row.push(
                    widget::icon::from_name(if ascending {
                        "pan-up-symbolic"
                    } else {
                        "pan-down-symbolic"
                    })
                    .size(16),
                );
            }
            if !sortable {
                return row.width(width).into();
            }
            let heading = widget::button::custom(row)
                .width(width)
                .padding([space_xxxs, 0])
                .class(theme::Button::Text)
                .on_press(Message::ToggleSort(column));
            #[cfg(feature = "a11y")]
            let heading = {
                let id = self.column_heading_ids[column as usize].clone();
                let heading = heading.id(id.clone()).name(match direction {
                    Some(true) => fl!("sort-column-ascending", column = name),
                    Some(false) => fl!("sort-column-descending", column = name),
                    None => name,
                });
                mouse_area::MouseArea::new(heading).a11y_column_header(id, direction)
            };
            heading.into()
        };

        let heading_row = widget::row::with_children([
            heading_item(fl!("name"), Length::Fill, HeadingOptions::Name),
            if self.location.is_trash() {
                heading_item(
                    fl!("trashed-on"),
                    Length::Fixed(LIST_MODIFIED_WIDTH),
                    HeadingOptions::TrashedOn,
                )
            } else {
                heading_item(
                    fl!("modified"),
                    Length::Fixed(LIST_MODIFIED_WIDTH),
                    HeadingOptions::Modified,
                )
            },
            heading_item(
                fl!("size"),
                Length::Fixed(LIST_SIZE_WIDTH),
                HeadingOptions::Size,
            ),
        ])
        .align_y(Alignment::Center)
        .height(Length::Fixed((space_m + 4).into()))
        .padding([0, space_xxs]);

        let accent_rule =
            rule::horizontal(1).class(theme::Rule::Custom(Box::new(|theme| rule::Style {
                color: theme.cosmic().accent_color().into(),
                radius: 0.0.into(),
                fill_mode: rule::FillMode::Full,
                snap: true,
            })));
        let heading_rule = widget::container(rule::horizontal(1))
            .padding([0, theme::active().cosmic().corner_radii.radius_xs[0] as u16]);

        if let Some(edit_location) = &self.edit_location {
            let mut text_input = None;

            //TODO: allow editing other locations
            if let Location::Network(ref uri, ..) = edit_location.location {
                let location = edit_location.location.clone();
                text_input = Some(
                    widget::text_input("", uri.clone())
                        .id(self.edit_location_id.clone())
                        .on_input(move |input| {
                            Message::EditLocation(Some(location.with_uri(input).into()))
                        })
                        .on_submit(|_| Message::EditLocationSubmit)
                        .line_height(1.0),
                );
            } else if let Some(resolved_location) = edit_location.resolve()
                && let Some(path) = resolved_location.path_opt().cloned()
            {
                text_input = Some(
                    widget::text_input("", path.to_string_lossy().into_owned())
                        .id(self.edit_location_id.clone())
                        .on_input(move |input| {
                            Message::EditLocation(Some(
                                resolved_location.with_path(PathBuf::from(input)).into(),
                            ))
                        })
                        .on_submit(|_| Message::EditLocationSubmit)
                        .on_tab(Message::EditLocationTab)
                        .on_unfocus(Message::EditLocation(None))
                        .line_height(1.0),
                );
            }
            if let Some(text_input) = text_input {
                row = row.push(
                    widget::button::custom(
                        widget::icon::from_name("window-close-symbolic").size(16),
                    )
                    .on_press(Message::EditLocation(None))
                    .padding(space_xxs)
                    .class(theme::Button::Icon),
                );
                let mut popover =
                    widget::popover(text_input).position(widget::popover::Position::Bottom);
                if let Some(completions) = &edit_location.completions
                    && !completions.is_empty()
                {
                    let mut column =
                        widget::column::with_capacity(completions.len()).padding(space_xxs);
                    for (i, (name, _path)) in completions.iter().enumerate() {
                        let selected = edit_location.selected == Some(i);
                        column = column.push(
                            widget::button::custom(widget::text::body(name))
                                //TODO: match to design
                                .class(if selected {
                                    theme::Button::Standard
                                } else {
                                    theme::Button::HeaderBar
                                })
                                .on_press(Message::EditLocationComplete(i))
                                .padding(space_xxs)
                                .width(Length::Fill),
                        );
                    }
                    popover = popover.popup(
                        widget::container(column)
                            .class(theme::Container::Dropdown)
                            //TODO: This is a hack to get the popover to be the right width
                            .max_width(size.width - 140.0),
                    );
                }
                row = row.push(popover);
                let mut column = widget::column::with_capacity(4).padding([0, space_s]);
                column = column.push(row);
                column = column.push(accent_rule);
                if (self.config.view == View::List || self.search.is_some()) && !condensed {
                    column = column.push(heading_row);
                    column = column.push(heading_rule);
                }
                return column.into();
            }
        } else if let Some(path) = self.location.path_opt() {
            row = row.push(
                crate::mouse_area::MouseArea::new(
                    widget::button::custom(widget::icon::from_name("edit-symbolic").size(16))
                        .padding(space_xxs)
                        .class(theme::Button::Icon)
                        .on_press(Message::EditLocation(Some(self.location.clone().into()))),
                )
                .on_middle_press(move |_| Message::OpenInNewTab(path.clone())),
            );
            w += f32::from(space_xxs).mul_add(2.0, 16.0);
        }

        let mut children: Vec<Element<_>> = Vec::new();
        match &self.location {
            Location::Desktop(path, ..)
            | Location::Path(path)
            | Location::Search(SearchLocation::Path(path), ..) => {
                let excess_str = "...";
                let excess_width = text_width_body(excess_str);
                for (index, (location, name)) in self.location_ancestors.iter().enumerate() {
                    let Some(ancestor) = location.path_opt() else {
                        continue;
                    };
                    let (name_width, name_text) = if children.is_empty() {
                        (
                            text_width_heading(name),
                            widget::text::heading(name.clone())
                                .wrapping(text::Wrapping::None)
                                .ellipsize(text::Ellipsize::End(
                                    text::EllipsizeHeightLimit::Lines(1),
                                )),
                        )
                    } else {
                        children.push(
                            widget::icon::from_name("go-next-symbolic")
                                .size(16)
                                .icon()
                                .into(),
                        );
                        w += 16.0;
                        (
                            text_width_body(name),
                            widget::text::body(name.clone()).wrapping(text::Wrapping::None),
                        )
                    };

                    // Add padding for mouse area
                    w += 2.0 * f32::from(space_xxxs);

                    let mut row = widget::row::with_capacity(2)
                        .align_y(Alignment::Center)
                        .spacing(space_xxxs);
                    //TODO: figure out why this hardcoded offset is needed after the first item is ellipsed
                    let overflow_offset = 64.0;
                    let overflow = w + name_width + overflow_offset > size.width && index > 0;
                    if overflow {
                        row = row.push(widget::text::body(excess_str));
                        w += excess_width;
                    } else {
                        row = row.push(name_text);
                        w += name_width;
                    }

                    let mouse_area = crate::mouse_area::MouseArea::new(
                        widget::button::custom(row)
                            .padding(space_xxxs)
                            .class(if self.location_context_menu_index == Some(index) {
                                theme::Button::LinkActive
                            } else {
                                theme::Button::Link
                            })
                            .on_press(if self.search.is_some() {
                                Message::Location(Location::Path(ancestor.to_path_buf()))
                            } else if ancestor == path {
                                Message::EditLocation(Some(self.location.clone().into()))
                            } else {
                                Message::Location(location.clone())
                            }),
                    );

                    let mouse_area = if let Location::Path(_) = &self.location {
                        mouse_area
                            .on_middle_press(move |_| Message::OpenInNewTab(ancestor.to_path_buf()))
                    } else {
                        mouse_area
                    };

                    // Each breadcrumb carries the menu for its own ancestor index
                    let context_menu =
                        widget::context_menu(mouse_area, Some(menu::location_context_menu(index)))
                            .on_open(Message::LocationContextMenuIndex(Some(index)))
                            .on_close(Message::LocationContextMenuIndex(None));
                    children.push(self.dnd_dest(location, self.place_context_menu(context_menu)));

                    if overflow {
                        break;
                    }
                }
                children.reverse();
            }
            Location::Trash | Location::Search(SearchLocation::Trash, ..) => {
                children.push(
                    widget::button::custom(widget::text::heading(fl!("trash")))
                        .padding(space_xxxs)
                        .on_press(Message::Location(Location::Trash))
                        .class(theme::Button::Text)
                        .into(),
                );
            }
            Location::Recents | Location::Search(SearchLocation::Recents, ..) => {
                children.push(
                    widget::button::custom(widget::text::heading(fl!("recents")))
                        .padding(space_xxxs)
                        .on_press(Message::Location(Location::Recents))
                        .class(theme::Button::Text)
                        .into(),
                );
            }
            Location::Network(uri, display_name, path) => {
                children.push(
                    widget::button::custom(widget::text::heading(display_name))
                        .padding(space_xxxs)
                        .on_press(Message::Location(Location::Network(
                            uri.clone(),
                            display_name.clone(),
                            path.clone(),
                        )))
                        .class(theme::Button::Text)
                        .into(),
                );
            }
        }

        row = row.extend(children);
        let mut column = widget::column::with_capacity(4).padding([0, space_s]);
        column = column.push(row);
        column = column.push(accent_rule);

        if (self.config.view == View::List || self.search.is_some()) && !condensed {
            column = column.push(heading_row);
            column = column.push(heading_rule);
        }

        column.into()
    }

    pub fn empty_view(&self, has_hidden: bool) -> Element<'_, Message> {
        if self.search.is_some() {
            return widget::space::vertical().height(Length::Fill).into();
        }

        let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();

        mouse_area::MouseArea::new(widget::column::with_children([widget::container(
            match self.mode {
                Mode::App | Mode::Dialog(_) => widget::column::with_children([
                    widget::icon::from_name("folder-symbolic")
                        .size(64)
                        .icon()
                        .into(),
                    widget::text::body(
                        if self
                            .folder_filter
                            .as_ref()
                            .is_some_and(|filter| filter.matching.is_some())
                        {
                            fl!("folder-filter-empty")
                        } else if has_hidden {
                            fl!("empty-folder-hidden")
                        } else {
                            fl!("empty-folder")
                        },
                    )
                    .into(),
                ]),
                Mode::Desktop => widget::column::with_capacity(0),
            }
            .align_x(Alignment::Center)
            .spacing(space_xxs),
        )
        .center(Length::Fill)
        .into()]))
        .on_press(|_| Message::Click(None))
        .into()
    }

    fn grid_view(
        &self,
        drag_row: &mouse_area::NativeDragRow,
    ) -> (
        Option<Element<'static, Message>>,
        Element<'_, Message>,
        bool,
    ) {
        let cosmic_theme::Spacing {
            space_xxs,
            space_xxxs,
            ..
        } = theme::spacing();

        let mut icon_sizes = self.config.icon_sizes;

        let mut grid_spacing = space_xxs;
        if let Location::Desktop(_path, _output, desktop_config) = &self.location {
            icon_sizes.grid = desktop_config.icon_size;
            grid_spacing = desktop_config.grid_spacing_for(space_xxs);
        }

        let text_height = 3 * 20; // 3 lines of text
        let item_width = (3 * space_xxs + icon_sizes.grid() + 3 * space_xxs) as usize;
        let item_height =
            (space_xxxs + icon_sizes.grid() + space_xxxs + text_height + space_xxxs) as usize;

        let (width, height) = match self.size_opt.get() {
            Some(size) => (
                (size.width.floor() as usize)
                    .saturating_sub(2 * (space_xxs as usize))
                    .max(item_width),
                (size.height.floor() as usize).max(item_height),
            ),
            None => (item_width, item_height),
        };

        let (cols, column_spacing) = {
            let width_m1 = width.saturating_sub(item_width);
            let cols_m1 = width_m1 / (item_width + grid_spacing as usize);
            let cols = cols_m1 + 1;
            let spacing = width_m1
                .checked_div(cols_m1)
                .unwrap_or(0)
                .saturating_sub(item_width);
            (cols, spacing as u16)
        };

        let rows = {
            let height_m1 = height.saturating_sub(item_height);
            let rows_m1 = height_m1 / (item_height + grid_spacing as usize);
            rows_m1 + 1
        };

        let desktop = matches!(self.mode, Mode::Desktop);
        let layout = ItemLayout::Grid {
            inset: f32::from(space_xxs),
            width: item_width as f32,
            height: item_height as f32,
            column_spacing: f32::from(column_spacing),
            row_spacing: f32::from(grid_spacing),
            columns: cols,
            desktop_rows: desktop.then_some(rows),
        };
        let scroll_y = self.scroll_opt.map_or(0.0, |offset| offset.y);
        let mut grid = widget::grid()
            .column_spacing(column_spacing)
            .row_spacing(grid_spacing)
            .padding(space_xxs.into());
        let mut dnd_items: Vec<(usize, (usize, usize), &Item)> = Vec::new();
        let mut drag_w_i = usize::MAX;
        let mut drag_n_i = usize::MAX;
        let mut drag_e_i = 0;
        let mut drag_s_i = 0;

        let mut column = widget::column::with_capacity(4);
        if let Some(items) = self.items_opt.as_ref()
            && let Some(order) = self.visible_indices()
        {
            self.place_items(layout, &order, items);
            if order.is_empty() {
                let hidden = items
                    .iter()
                    .any(|item| item.hidden && !self.config.show_hidden);
                return (None, self.empty_view(hidden), false);
            }

            let started = Instant::now();
            let row_count = layout.rows(order.len());
            let viewport_rows = layout.viewport_rows(scroll_y, height as f32, row_count);
            let (rendered, visible_order) = if desktop {
                // Desktop icons are column-major and use a different page geometry.
                (0..row_count, &order[..])
            } else {
                let first = viewport_rows.start * cols;
                let end = (viewport_rows.end * cols).min(order.len());
                (viewport_rows.clone(), &order[first..end])
            };
            let mut grid_elements: Vec<Vec<Element<_>>> = (0..rendered.len())
                .map(|_| Vec::with_capacity(cols))
                .collect();
            for &i in visible_order {
                let item = &items[i];
                let (row, col) = item.state.pos_opt.get().expect("grid item placed");
                let row_elements = &mut grid_elements[row - rendered.start];
                if viewport_rows.contains(&row) {
                    let name_button = widget::button::custom(widget::tooltip(
                        Item::grid_display_name(&item.display_name),
                        widget::text::body(&item.name),
                        widget::tooltip::Position::Bottom,
                    ))
                    .id(item.state.button_id.clone())
                    .padding([0, space_xxxs])
                    .class(button_style(
                        item.state.selected,
                        item.state.highlighted,
                        item.state.cut,
                        true,
                        true,
                        matches!(self.mode, Mode::Desktop),
                    ));
                    #[cfg(feature = "a11y")]
                    let name_button = name_button.name(item.name.clone());
                    let buttons: Vec<Element<Message>> = vec![
                        widget::button::custom(
                            widget::icon::icon(item.icon_handle_grid.clone())
                                .content_fit(ContentFit::Contain)
                                .size(icon_sizes.grid()),
                        )
                        .padding(space_xxxs)
                        .class(button_style(
                            item.state.selected,
                            item.state.highlighted,
                            item.state.cut,
                            false,
                            false,
                            false,
                        ))
                        .into(),
                        name_button.into(),
                    ];

                    let mut column = widget::column::with_capacity(buttons.len())
                        .align_x(Alignment::Center)
                        .height(Length::Fixed(item_height as f32))
                        .width(Length::Fixed(item_width as f32));
                    for (_index, button) in buttons.into_iter().enumerate() {
                        let button = mouse_area::MouseArea::new(button);
                        #[cfg(feature = "a11y")]
                        let button = if _index == 0 {
                            button.a11y_decorative()
                        } else {
                            button
                        };
                        column = column.push(button.on_right_press_no_capture().on_right_press(
                            move |point_opt| Message::RightClick(point_opt, Some(i)),
                        ));
                    }

                    let column: Element<Message> =
                        if item.metadata.is_dir() && item.location_opt.is_some() {
                            self.dnd_dest(&item.location_opt.clone().unwrap(), column)
                        } else {
                            column.into()
                        };

                    if item.state.selected {
                        dnd_items.push((i, (row, col), item));
                        drag_w_i = drag_w_i.min(col);
                        drag_n_i = drag_n_i.min(row);
                        drag_e_i = drag_e_i.max(col);
                        drag_s_i = drag_s_i.max(row);
                    }
                    let mouse_area = crate::mouse_area::MouseArea::new(column);
                    let mouse_area = if item.path_opt().is_some() {
                        mouse_area.native_drag_row(drag_row, i)
                    } else {
                        mouse_area
                    };
                    #[cfg(feature = "a11y")]
                    let mouse_area = mouse_area
                        .a11y_selection(item.state.button_id.clone(), item.state.selected);
                    let mouse_area = mouse_area
                        .on_press(move |_| Message::Click(Some(i)))
                        .on_double_click(move |_| Message::DoubleClick(Some(i)))
                        .on_release(move |_| Message::ClickRelease(Some(i)))
                        .on_middle_press(move |_| Message::MiddleClick(i))
                        .on_enter(move || Message::HighlightActivate(i))
                        .on_exit(move || Message::HighlightDeactivate(i));
                    row_elements.push(Element::from(mouse_area));
                } else if row_elements.is_empty() {
                    row_elements.push(Element::from(
                        widget::column::with_capacity(0)
                            .width(Length::Fill)
                            .height(Length::Fixed(item_height as f32)),
                    ));
                }
            }

            for row_elements in grid_elements {
                for element in row_elements {
                    grid = grid.push(element);
                }
                grid = grid.insert_row();
            }

            let row_pitch = layout.row_pitch();
            if rendered.start > 0 {
                column = column.push(space::vertical().height(rendered.start as f32 * row_pitch));
            }
            column = column.push(grid);
            if rendered.end < row_count {
                column = column
                    .push(space::vertical().height((row_count - rendered.end) as f32 * row_pitch));
            }

            let content_height = layout.content_height(row_count);
            self.content_height_opt.set(Some(content_height));
            let top_deduct = f32::from(7 * space_xxs);
            self.item_view_size_opt
                .set(self.size_opt.get().map(|s| Size {
                    width: s.width,
                    height: (s.height - top_deduct).max(0.0),
                }));
            let spacer_height = height as f32 - content_height - top_deduct;
            if spacer_height > 0.0 {
                column = column.push(space::vertical().height(spacer_height));
            }
            log::trace!(
                "listing phase=grid-widgets visible={} total={} view_us={}",
                visible_order.len(),
                order.len(),
                started.elapsed().as_micros()
            );
        }

        let drag_list = (self.drag_paths.is_some() && !dnd_items.is_empty()).then(|| {
            let mut dnd_grid = widget::grid()
                .column_spacing(column_spacing)
                .row_spacing(grid_spacing)
                .padding(space_xxs.into());

            let mut dnd_item_i = 0;
            for r in drag_n_i..=drag_s_i {
                dnd_grid = dnd_grid.insert_row();
                for c in drag_w_i..=drag_e_i {
                    let Some((i, (row, col), item)) = dnd_items.get(dnd_item_i) else {
                        break;
                    };
                    if *row == r && *col == c {
                        let buttons = vec![
                            widget::button::custom(
                                widget::icon::icon(item.icon_handle_grid.clone())
                                    .content_fit(ContentFit::Contain)
                                    .size(icon_sizes.grid()),
                            )
                            .on_press(Message::Click(Some(*i)))
                            .padding(space_xxxs)
                            .class(button_style(
                                item.state.selected,
                                item.state.highlighted,
                                item.state.cut,
                                false,
                                false,
                                false,
                            )),
                            widget::button::custom(Item::grid_display_name(
                                item.display_name.clone(),
                            ))
                            .id(item.state.button_id.clone())
                            .on_press(Message::Click(Some(*i)))
                            .padding([0, space_xxxs])
                            .class(button_style(
                                item.state.selected,
                                item.state.highlighted,
                                item.state.cut,
                                true,
                                true,
                                false,
                            )),
                        ];

                        let column =
                            widget::column::with_children(buttons.into_iter().map(Element::from))
                                .align_x(Alignment::Center)
                                .height(Length::Fixed(item_height as f32))
                                .width(Length::Fixed(item_width as f32));

                        dnd_grid = dnd_grid.push(column);
                        dnd_item_i += 1;
                    } else {
                        dnd_grid = dnd_grid.push(
                            widget::container(space::vertical().height(item_width as f32))
                                .height(Length::Fixed(item_height as f32)),
                        );
                    }
                }
            }
            Element::from(dnd_grid)
        });

        let mouse_area = mouse_area::MouseArea::new(column.width(Length::Fill))
            .on_press(|_| Message::Click(None))
            .on_auto_scroll(Message::AutoScroll)
            .on_drag(move |rect_opt| self.on_drag(rect_opt))
            .on_drag_end(|_| Message::DragEnd)
            .show_drag_rect(self.mode.multiple())
            .on_release(|_| Message::ClickRelease(None));

        (drag_list, mouse_area.into(), true)
    }

    fn search_result_path(item: &Item) -> Option<&Path> {
        match &item.metadata {
            ItemMetadata::Trash { entry, .. } => Some(&entry.original_path),
            _ => item.path_opt().map(PathBuf::as_path),
        }
    }

    pub(crate) fn search_result_parent(item: &Item) -> Option<String> {
        Self::search_result_path(item)?
            .parent()
            .map(|parent| parent.display().to_string())
    }

    fn search_parent_caption(&self, item: &Item) -> Option<String> {
        let parent = Self::search_result_path(item)?.parent()?;
        if let Location::Search(SearchLocation::Path(root), ..) = &self.location
            && let Ok(relative) = parent.strip_prefix(root)
        {
            if !relative.as_os_str().is_empty() {
                return Some(relative.display().to_string());
            }
            // The scope already names the root. Label its row when a
            // same-named result in a descendant needs disambiguation.
            return self
                .items_opt
                .as_ref()
                .is_some_and(|items| {
                    items.iter().any(|other| {
                        other.name == item.name
                            && Self::search_result_path(other).and_then(Path::parent)
                                != Some(parent)
                    })
                })
                .then(|| fl!("search-parent-root"));
        }
        Some(parent.display().to_string())
    }

    fn list_view(
        &self,
        drag_row: &mouse_area::NativeDragRow,
    ) -> (
        Option<Element<'static, Message>>,
        Element<'_, Message>,
        bool,
    ) {
        let cosmic_theme::Spacing {
            space_s,
            space_xxs,
            space_xxxs,
            ..
        } = theme::spacing();

        let icon_sizes = self.config.icon_sizes;

        let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
        let condensed = size.width < LIST_FULL_MIN_WIDTH;
        let is_search = matches!(self.location, Location::Search(..));
        let icon_size = if condensed || is_search {
            icon_sizes.list_condensed()
        } else {
            icon_sizes.list()
        };
        let row_padding = match self.config.list_density {
            ListDensity::Comfortable => space_xxs,
            ListDensity::Compact => space_xxxs,
        };
        // Body and caption presets reserve 21 and 17 logical pixels. Keep
        // both lines readable even with a small configured icon size.
        let minimum_text_height = if condensed || is_search { 38 } else { 21 };
        let row_height = icon_size.max(minimum_text_height) + 2 * row_padding;

        let mut column = widget::column::with_capacity(3);
        let mut y: f32 = 0.0;

        let rule_padding = theme::active().cosmic().corner_radii.radius_xs[0] as u16;

        let mut drag_items = Vec::new();
        if let Some(items) = self.items_opt.as_ref()
            && let Some(order) = self.visible_indices()
        {
            let layout = ItemLayout::List {
                inset: f32::from(space_s),
                width: (size.width - f32::from(2 * space_s)).max(0.0),
                height: f32::from(row_height),
            };
            self.place_items(layout, &order, items);
            if order.is_empty() {
                let hidden = items
                    .iter()
                    .any(|item| item.hidden && !self.config.show_hidden);
                return (None, self.empty_view(hidden), false);
            }
            let started = Instant::now();
            let rows = order.len();
            y = layout.content_height(rows);
            self.content_height_opt.set(Some(y));
            let rendered = layout.viewport_rows(
                self.scroll_opt.map_or(0.0, |offset| offset.y),
                size.height,
                rows,
            );
            let row_pitch = layout.row_pitch();
            if rendered.start > 0 {
                column =
                    column.push(space::vertical().height(rendered.start as f32 * row_pitch - 1.0));
            }
            for count in rendered.clone() {
                let i = order[count];
                let item = &items[i];
                if count > 0 {
                    column = column
                        .push(widget::container(rule::horizontal(1)).padding([0, rule_padding]));
                }

                let button_row = {
                    let modified_text = match &item.metadata {
                        ItemMetadata::Path { metadata, .. } => match metadata.modified() {
                            Ok(time) => self.format_time(time).to_string(),
                            Err(_) => String::new(),
                        },
                        ItemMetadata::Trash { entry, .. } => match entry.time_deleted {
                            Some(time) => self.format_time(time).to_string(),
                            None => String::new(),
                        },
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath { .. } => match item.metadata.modified() {
                            Some(mtime) => self.format_time(mtime).to_string(),
                            None => String::new(),
                        },
                        _ => String::new(),
                    };

                    let size_text = match &item.metadata {
                        ItemMetadata::Path {
                            metadata,
                            children_opt,
                            ..
                        } => {
                            if metadata.is_dir() {
                                //TODO: translate
                                if let Some(children) = children_opt {
                                    if *children == 1 {
                                        format!("{children} item")
                                    } else {
                                        format!("{children} items")
                                    }
                                } else {
                                    String::new()
                                }
                            } else {
                                format_size(metadata.len())
                            }
                        }
                        ItemMetadata::Trash { size, .. } => match size {
                            TrashItemSize::Entries(_) if is_search => String::new(),
                            TrashItemSize::Entries(entries) => {
                                //TODO: translate
                                if *entries == 1 {
                                    format!("{entries} item")
                                } else {
                                    format!("{entries} items")
                                }
                            }
                            TrashItemSize::Bytes(bytes) => format_size(*bytes),
                        },
                        ItemMetadata::SimpleDir { entries } => {
                            //TODO: translate
                            if *entries == 1 {
                                format!("{entries} item")
                            } else {
                                format!("{entries} items")
                            }
                        }
                        ItemMetadata::SimpleFile { size } => format_size(*size),
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath {
                            size_opt,
                            children_opt,
                            is_dir,
                            ..
                        } => {
                            if *is_dir {
                                // Children are not counted on remote filesystems
                                match children_opt {
                                    //TODO: translate
                                    Some(1) => "1 item".to_string(),
                                    Some(child_count) => format!("{child_count} items"),
                                    None => String::new(),
                                }
                            } else {
                                format_size(size_opt.unwrap_or_default())
                            }
                        }
                    };

                    let full_parent = is_search
                        .then(|| Self::search_result_parent(item))
                        .flatten();
                    let caption = if is_search {
                        self.search_parent_caption(item)
                    } else if condensed {
                        match (modified_text.is_empty(), size_text.is_empty()) {
                            (true, true) => None,
                            (true, false) => Some(size_text.clone()),
                            (false, true) => Some(modified_text.clone()),
                            (false, false) => Some(format!("{modified_text} · {size_text}")),
                        }
                    } else {
                        None
                    };
                    let make_row = || {
                        let mut filename = widget::column::with_capacity(2)
                            .width(Length::Fill)
                            .push(Item::list_display_name(item.display_name.clone()));
                        if let Some(caption) = &caption {
                            filename =
                                filename.push(widget::text::caption(caption.clone()).ellipsize(
                                    text::Ellipsize::Middle(text::EllipsizeHeightLimit::Lines(1)),
                                ));
                        }
                        let icon = if condensed || is_search {
                            &item.icon_handle_list_condensed
                        } else {
                            &item.icon_handle_list
                        };
                        let mut row = widget::row::with_capacity(4)
                            .push(
                                widget::icon::icon(icon.clone())
                                    .content_fit(ContentFit::Contain)
                                    .size(icon_size),
                            )
                            .push(filename)
                            .height(Length::Fixed(f32::from(row_height)))
                            .align_y(Alignment::Center)
                            .spacing(space_xxs);
                        if !condensed {
                            row = row
                                .push(
                                    widget::text::body(modified_text.clone())
                                        .width(Length::Fixed(LIST_MODIFIED_WIDTH))
                                        .align_x(text::Alignment::Right)
                                        .ellipsize(text::Ellipsize::End(
                                            text::EllipsizeHeightLimit::Lines(1),
                                        )),
                                )
                                .push(
                                    widget::text::body(size_text.clone())
                                        .width(Length::Fixed(LIST_SIZE_WIDTH))
                                        .align_x(text::Alignment::Right)
                                        .ellipsize(text::Ellipsize::End(
                                            text::EllipsizeHeightLimit::Lines(1),
                                        )),
                                );
                        }
                        row
                    };

                    let key = self.search.as_ref().and_then(|search| {
                        search.rows.get(i).map(|rank| {
                            Arc::new(SearchRowKey {
                                generation: search.run.generation,
                                path: rank.path().to_path_buf(),
                            })
                        })
                    });
                    let button = |row: Element<'static, Message>, interactive: bool| {
                        let button = widget::button::custom(row)
                            .width(Length::Fill)
                            .id(item.state.button_id.clone())
                            .padding([0, space_xxs])
                            .class(button_style(
                                item.state.selected,
                                item.state.highlighted,
                                item.state.cut,
                                true,
                                true,
                                false,
                            ));
                        #[cfg(feature = "a11y")]
                        let button = {
                            let name = item.name.clone();
                            let label = if let Some(parent) = &full_parent {
                                fl!(
                                    "search-result-accessible-label",
                                    name = name,
                                    folder = parent.as_str()
                                )
                            } else {
                                name
                            };
                            button.name(label)
                        };
                        let press = SearchRowInteraction::Click.target(key.as_ref(), i);
                        let double_click =
                            SearchRowInteraction::DoubleClick.target(key.as_ref(), i);
                        let release = SearchRowInteraction::Release.target(key.as_ref(), i);
                        let middle = SearchRowInteraction::MiddleClick.target(key.as_ref(), i);
                        let enter = SearchRowInteraction::Highlight.target(key.as_ref(), i);
                        let exit = SearchRowInteraction::Unhighlight.target(key.as_ref(), i);
                        let right_key = key.clone();
                        let mouse_area = crate::mouse_area::MouseArea::new(button);
                        let mouse_area = if interactive && item.path_opt().is_some() {
                            mouse_area.native_drag_row(drag_row, i)
                        } else {
                            mouse_area
                        };
                        #[cfg(feature = "a11y")]
                        let mouse_area = mouse_area
                            .a11y_selection(item.state.button_id.clone(), item.state.selected);
                        mouse_area
                            .on_press(move |_| press.clone())
                            .on_double_click(move |_| double_click.clone())
                            .on_release(move |_| release.clone())
                            .on_middle_press(move |_| middle.clone())
                            .on_enter(move || enter.clone())
                            .on_exit(move || exit.clone())
                            .on_right_press_no_capture()
                            .on_right_press(move |point| {
                                SearchRowInteraction::RightClick(point)
                                    .target(right_key.as_ref(), i)
                            })
                    };

                    let mut hint = widget::column::with_capacity(2)
                        .push(widget::text::body(item.name.clone()));
                    if let Some(parent) = &full_parent {
                        hint = hint.push(widget::text::caption(parent.clone()));
                    }
                    let button_row = button(
                        widget::tooltip(
                            make_row(),
                            widget::container(hint).max_width(480.0),
                            widget::tooltip::Position::Bottom,
                        )
                        .into(),
                        true,
                    );
                    let button_row: Element<_> = if item.metadata.is_dir()
                        && let Some(location) = item.location_opt.as_ref()
                    {
                        self.dnd_dest(location, button_row)
                    } else {
                        button_row.into()
                    };

                    if self.drag_paths.is_some() && item.state.selected {
                        drag_items.push(
                            widget::container(button(make_row().into(), false))
                                .width(Length::Shrink)
                                .into(),
                        );
                    } else if !drag_items.is_empty() {
                        drag_items.push(
                            space::vertical()
                                .height(Length::Fixed(f32::from(row_height)))
                                .into(),
                        );
                    }

                    button_row
                };
                column = column.push(button_row);
            }
            if rendered.end < rows {
                column =
                    column.push(space::vertical().height((rows - rendered.end) as f32 * row_pitch));
            }
            log::trace!(
                "listing phase=list-widgets visible={} total={rows} view_us={}",
                rendered.len(),
                started.elapsed().as_micros()
            );
        }
        //TODO: HACK If we don't reach the bottom of the view, go ahead and add a spacer to do that
        {
            let top_deduct = (if condensed || is_search { 6 } else { 9 }) * space_xxs;

            self.item_view_size_opt
                .set(self.size_opt.get().map(|s| Size {
                    width: s.width,
                    height: s.height - f32::from(top_deduct),
                }));

            let spacer_height = size.height - y - f32::from(top_deduct);
            if spacer_height > 0. {
                column = column.push(widget::container(space::vertical().height(spacer_height)));
            }
        }
        let drag_col = (!drag_items.is_empty())
            .then(|| Element::from(widget::column::with_children(drag_items)));

        let mouse_area = mouse_area::MouseArea::new(column.padding([0, space_s]))
            .with_id(Id::new(format!("tab-{}-list-view", self.widget_namespace)))
            .on_press(|_| Message::Click(None))
            .on_auto_scroll(Message::AutoScroll)
            .on_drag(move |rect_opt| self.on_drag(rect_opt))
            .on_drag_end(|_| Message::DragEnd)
            .show_drag_rect(self.mode.multiple())
            .on_release(|_| Message::ClickRelease(None));

        (drag_col, mouse_area.into(), true)
    }

    pub fn view_responsive<'a>(
        &'a self,
        key_binds: &'a HashMap<KeyBind, Action>,
        modifiers: &'a Modifiers,
        size: Size,
        clipboard_paste_available: bool,
        context_actions: &'a [ContextActionPreset],
    ) -> Element<'a, Message> {
        // Update cached size
        self.size_opt.set(Some(size));

        let cosmic_theme::Spacing {
            space_xxxs,
            space_xxs,
            space_xs,
            ..
        } = theme::spacing();

        let location_view_opt = if matches!(self.mode, Mode::Desktop) {
            None
        } else {
            Some(self.location_view())
        };
        let view = if self.search.is_some() {
            View::List
        } else {
            self.config.view
        };
        let drag_row = mouse_area::NativeDragRow::default();
        let (drag_list, mut item_view, can_scroll) = match view {
            View::Grid => self.grid_view(&drag_row),
            View::List => self.list_view(&drag_row),
        };
        item_view = widget::container(item_view).width(Length::Fill).into();
        let drag_id = Id::new(format!("tab-{}-drag-source", self.widget_namespace));
        let item_view = DndSource::<Message, ClipboardCopy>::with_id(item_view, drag_id.clone());
        let action = if matches!(self.location, Location::Search(..)) {
            DndAction::Copy
        } else {
            DndAction::Copy | DndAction::Move
        };
        let drag_list = drag_list.map(RcElementWrapper::new);

        let tab_location = self.location.clone();
        let mouse_area = mouse_area::MouseArea::new(item_view)
            .native_drag(
                drag_row,
                self.drag_listing_generation,
                *modifiers,
                move |index, press_modifiers, clipboard, bounds, offset| {
                    let Some(files) = self
                        .drag_paths_for_press(index, press_modifiers)
                        .filter(|paths| !paths.is_empty())
                    else {
                        return false;
                    };
                    log::trace!(target: "cosmic_files::listing", "listing phase=drag-start files={}", files.len());
                    // Register the source on the mounted widget and start only after a row press.
                    let mut source = DndSource::<Message, ClipboardCopy>::with_id(
                        space::vertical(),
                        drag_id.clone(),
                    )
                    .action(action)
                    .drag_content(move || ClipboardCopy::new(ClipboardKind::Copy, files.iter()));
                    if let Some(drag_list) = drag_list.clone().filter(|_| {
                        self.items_opt
                            .as_ref()
                            .and_then(|items| items.get(index))
                            .is_some_and(|item| item.state.selected)
                    }) {
                        source = source.drag_icon(move |_| {
                            let state: tree::State = Widget::<Message, _, _>::state(&drag_list);
                            let offset = match view {
                                View::Grid => Vector::new(
                                    f32::from(space_xxs).mul_add(-3.0, -f32::from(space_xxxs)),
                                    -4. * f32::from(space_xxxs),
                                ),
                                View::List => Vector::ZERO,
                            };
                            (Element::from(drag_list.clone()).map(|_| ()), state, offset)
                        });
                    } else if let Some(item) =
                        self.items_opt.as_ref().and_then(|items| items.get(index))
                    {
                        let icon = item.icon_handle_list.clone();
                        let label = item.display_name.clone();
                        source = source.drag_icon(move |_| {
                            let drag_row = widget::row::with_children(vec![
                                widget::icon::icon(icon.clone()).into(),
                                widget::text::body(label.clone()).into(),
                            ])
                            .align_y(Alignment::Center)
                            .spacing(space_xxs);
                            let state = Widget::<(), _, _>::state(&drag_row);
                            (drag_row.into(), state, Vector::ZERO)
                        });
                    }
                    source.start_dnd(clipboard, bounds, offset);
                    true
                },
                Message::DragEnd,
            )
            .on_press(move |_point_opt| Message::Click(None))
            .on_release(|_| Message::ClickRelease(None))
            .on_resize(Message::Resize)
            .on_back_press(move |_point_opt| Message::GoPrevious)
            .on_forward_press(move |_point_opt| Message::GoNext)
            .on_scroll(|delta| respond_to_scroll_direction(delta, modifiers))
            .on_right_press(|_| Message::RightClickBackground);

        let items_area: Element<'_, Message> = if can_scroll {
            // FIXME: new responsive widget will remove the state from the scrollable
            // id_container with custom id forces the state to be extracted in a diff
            // pre-processing step
            widget::id_container(
                widget::scrollable(mouse_area)
                    .id(self.scrollable_id.clone())
                    .on_scroll(Message::Scroll)
                    .width(Length::Fill)
                    .height(Length::Fill),
                widget::Id::new(format!("tab-{}-scrollable", self.widget_namespace)),
            )
            .into()
        } else {
            mouse_area.into()
        };
        // Subscriptions can be collected before the responsive view repopulates
        // row geometry. Wake them again after the new placement is visible.
        let items_area = cosmic::iced::widget::sensor(items_area)
            .key(self.preview_layout_revision.get())
            .on_show(|_| Message::PreviewViewportReady);
        let restore_anchor = self.pending_scroll_anchor.is_some()
            && self.items_opt.is_some()
            && self.search.as_ref().is_none_or(|search| {
                !matches!(search.phase, SearchPhase::Idle | SearchPhase::Scanning)
            });
        let items_sensor = cosmic::iced::widget::sensor(items_area).key(restore_anchor);
        let items_area: Element<'_, Message> = if restore_anchor {
            // Wait for the new widget to be laid out so geometry and scroll state agree.
            items_sensor
                .on_show(|_| Message::RestoreScrollAnchor)
                .into()
        } else {
            items_sensor.into()
        };

        // Wrap the scrollable, not its content, so the popup anchors in window coordinates
        let context_menu = widget::context_menu(
            items_area,
            Some(menu::context_menu(
                self,
                key_binds,
                modifiers,
                clipboard_paste_available,
                context_actions,
            )),
        )
        .item_width(cosmic::widget::menu::ItemWidth::Uniform(360));

        let mut tab_column = widget::column::with_capacity(3);
        if let Some(location_view) = location_view_opt {
            tab_column = tab_column.push(location_view);
        }
        tab_column = tab_column.push(self.place_context_menu(context_menu));
        match &self.location {
            Location::Trash | Location::Search(SearchLocation::Trash, ..) => {
                if let Some(items) = self.items_opt()
                    && !items.is_empty()
                {
                    tab_column = tab_column.push(
                        widget::layer_container(widget::row::with_children([
                            widget::space::horizontal().into(),
                            widget::button::standard(fl!("empty-trash"))
                                .on_press(Message::EmptyTrash)
                                .into(),
                        ]))
                        .padding([space_xxs, space_xs])
                        .layer(cosmic_theme::Layer::Primary)
                        .apply(widget::container)
                        .padding([0, 0, 7, 0]),
                    );
                }
            }
            Location::Recents | Location::Search(SearchLocation::Recents, ..) => {
                if let Some(items) = self.items_opt()
                    && !items.is_empty()
                {
                    tab_column = tab_column.push(
                        widget::layer_container(widget::row::with_children([
                            widget::space::horizontal().into(),
                            widget::button::standard(fl!("clear-recents-history"))
                                .on_press(Message::ClearRecents)
                                .into(),
                        ]))
                        .padding([space_xxs, space_xs])
                        .layer(cosmic_theme::Layer::Primary)
                        .apply(widget::container)
                        .padding([0, 0, 7, 0]),
                    );
                }
            }
            Location::Network(uri, _display_name, _path) if uri == "network:///" => {
                tab_column = tab_column.push(
                    widget::layer_container(widget::row::with_children([
                        widget::space::horizontal().into(),
                        widget::button::standard(fl!("add-network-drive"))
                            .on_press(Message::AddNetworkDrive)
                            .into(),
                    ]))
                    .padding([space_xxs, space_xs])
                    .layer(cosmic_theme::Layer::Primary)
                    .apply(widget::container)
                    .padding([0, 0, 7, 0]),
                );
            }
            _ => {}
        }
        let mut tab_view = widget::container(tab_column)
            .height(Length::Fill)
            .width(Length::Fill);

        // Desktop will not show DnD indicator
        if self.dnd_hovered.as_ref().map(|(l, _)| l) == Some(&tab_location)
            && !matches!(self.mode, Mode::Desktop)
        {
            tab_view = tab_view.style(|t| {
                let mut a = widget::container::Style::default();
                let c = t.cosmic();
                a.border = cosmic::iced::core::Border {
                    color: (c.accent_color()).into(),
                    width: 1.,
                    radius: c.radius_0().into(),
                };
                a
            });
        }

        let tab_location_2 = self.location.clone();
        let tab_location_3 = self.location.clone();
        let dnd_dest = DndDestination::for_data(tab_view, move |data, action| {
            if let Some(mut data) = data {
                if action == DndAction::Copy {
                    Message::Drop(Some((tab_location.clone(), data)))
                } else if action == DndAction::Move {
                    data.kind = ClipboardKind::Cut { is_dnd: true };
                    Message::Drop(Some((tab_location.clone(), data)))
                } else {
                    log::warn!("unsupported action: {action:?}");
                    Message::Drop(None)
                }
            } else {
                Message::Drop(None)
            }
        })
        .on_enter(move |_, _, _| Message::DndEnter(tab_location_2.clone()))
        .on_leave(move || Message::DndLeave(tab_location_3.clone()));

        dnd_dest.into()
    }
    pub fn multi_preview_view<'a>(
        &'a self,
        mime_app_cache_opt: Option<&'a mime_app::MimeAppCache>,
    ) -> Element<'a, Message> {
        let cosmic_theme::Spacing {
            space_xxxs,
            space_m,
            ..
        } = theme::spacing();

        let mut column = widget::column::with_capacity(4).spacing(space_m);

        let handle = widget::icon::from_name("text-x-generic")
            .size(IconSizes::default().grid())
            .handle();

        let icon = widget::icon::icon(handle.clone())
            .content_fit(ContentFit::Contain)
            .size(IconSizes::default().grid());

        let icon_container1 = widget::container(icon.clone()).padding(padding::bottom(10).left(10));
        let icon_container2 =
            widget::container(icon.clone()).padding(padding::top(5).bottom(5).left(5).right(5));
        let icon_container3 = widget::container(icon).padding(padding::top(10).right(10));
        let stack = stack![icon_container1, icon_container2, icon_container3];

        column = column.push(
            widget::container(stack)
                .center_x(Length::Fill)
                .max_height(THUMBNAIL_SIZE as f32),
        );

        let selected_items: Vec<&Item> = self.items_opt().map_or(Vec::new(), |items| {
            items
                .iter()
                .filter(|item| {
                    if item.state.selected {
                        item.location_opt
                            .as_ref()
                            .and_then(Location::path_opt)
                            .is_some()
                    } else {
                        false
                    }
                })
                .collect()
        });

        let mut details = widget::column::with_capacity(3).spacing(space_xxxs);
        details = details.push(widget::text::body(fl!(
            "items",
            items = selected_items.len()
        )));

        let mut total_size: u64 = 0;
        let mut mime_type_counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut user_name: BTreeSet<String> = BTreeSet::new();
        let mut mode_user: BTreeSet<u32> = BTreeSet::new();
        let mut group_name: BTreeSet<String> = BTreeSet::new();
        let mut mode_group: BTreeSet<u32> = BTreeSet::new();
        let mut mode_other: BTreeSet<u32> = BTreeSet::new();
        let mut calculating_dir_size = false;
        let mut dir_size_error: Option<String> = None;

        for item in selected_items.iter() {
            *mime_type_counts.entry(item.mime.to_string()).or_insert(0) += 1;

            if let Some(metadata) = item.file_metadata() {
                if metadata.is_dir() {
                    match &item.dir_size {
                        DirSize::Calculating(_) => {
                            calculating_dir_size = true;
                        }
                        DirSize::Directory(size) => {
                            total_size = total_size.saturating_add(*size);
                        }
                        DirSize::NotDirectory => (),
                        DirSize::Error(err) => {
                            dir_size_error = Some(err.clone());
                        }
                    };
                } else {
                    total_size = total_size.saturating_add(metadata.len());
                }
                #[cfg(unix)]
                {
                    let mode = metadata.mode();
                    user_name.insert(
                        uzers::get_user_by_uid(metadata.uid())
                            .and_then(|user| user.name().to_str().map(ToOwned::to_owned))
                            .unwrap_or_default(),
                    );
                    mode_user.insert(get_mode_part(mode, MODE_SHIFT_USER));
                    group_name.insert(
                        uzers::get_group_by_gid(metadata.gid())
                            .and_then(|group| group.name().to_str().map(ToOwned::to_owned))
                            .unwrap_or_default(),
                    );
                    mode_group.insert(get_mode_part(mode, MODE_SHIFT_GROUP));
                    mode_other.insert(get_mode_part(mode, MODE_SHIFT_OTHER));
                }
            }
        }
        let mut mime_types: Vec<(String, u64)> = mime_type_counts.into_iter().collect();
        mime_types.sort_by(|(_, v1), (_, v2)| v2.cmp(v1));

        // Limit the number of displayed mime types
        let limit = usize::min(10, mime_types.len());

        let mut mime_type_strings: Vec<String> = mime_types[..limit]
            .iter()
            .map(|(mime, count)| format!("{} ({})", mime, count))
            .collect();

        if mime_types.len() > limit {
            mime_type_strings.push("...".to_string());
        }

        details = details.push(widget::text::body(fl!(
            "type",
            mime = mime_type_strings.join(", ")
        )));

        let size = {
            if calculating_dir_size {
                fl!("calculating")
            } else if let Some(error) = dir_size_error {
                error
            } else {
                format_size(total_size)
            }
        };

        details = details.push(widget::text::body(fl!("item-size", size = size)));

        column = column.push(details);

        column = column.push(widget::button::standard(fl!("open")).on_press(Message::Open(None)));

        let mut settings = Vec::new();
        // Only allow modifying open-with if all mime types are the same
        if mime_types.len() == 1
            && let Some(mime) = mime_types
                .first()
                .and_then(|(mime, _)| mime.parse::<Mime>().ok())
            && let Some(mime_app_cache) = mime_app_cache_opt
        {
            let mime_apps = mime_app_cache.get_apps_for_mime(&mime, false);
            if !mime_apps.is_empty() {
                let mime_closure = mime.clone();
                let (names, icons) = mime_apps
                    .iter()
                    .map(|(app, _)| (Cow::Owned(app.name.clone()), app.icon()))
                    .collect::<(Vec<_>, Vec<_>)>();
                settings.push(
                    widget::settings::item::builder(fl!("open-with")).control(
                        Element::from(
                            widget::dropdown(
                                names,
                                mime_apps.iter().position(|(x, _)| x.is_default(&mime)),
                                move |index| (index, mime_closure.clone()),
                            )
                            .icons(Cow::Owned(icons)),
                        )
                        .map(move |(index, mime)| {
                            let mime_app = &mime_apps[index].0;
                            Message::SetOpenWith(mime, mime_app.id.clone())
                        }),
                    ),
                );
            }
        }

        #[cfg(unix)]
        {
            // Only return mode part if it's the only one
            fn selected_mode_part(mut modes: BTreeSet<u32>) -> Option<usize> {
                match (modes.pop_first(), modes.pop_first()) {
                    (Some(mode), None) => Some(mode.try_into().unwrap()),
                    _ => None,
                }
            }

            // Convert a limited number of values from a set into a comma separated list
            fn join_set(set: BTreeSet<String>) -> String {
                let limit = 5;
                let mut title = set.into_iter().collect::<Vec<String>>();
                if title.len() > limit {
                    title.truncate(limit);
                    title.push("...".to_string());
                }
                title.join(", ")
            }

            let mode_part_user = selected_mode_part(mode_user);
            settings.push(
                widget::settings::item::builder(join_set(user_name))
                    .description(fl!("owner"))
                    .control(
                        widget::dropdown(
                            Cow::Borrowed(MODE_NAMES.as_slice()),
                            mode_part_user,
                            move |selected| {
                                Message::ShiftPermissions(
                                    None,
                                    MODE_SHIFT_USER,
                                    selected.try_into().unwrap(),
                                )
                            },
                        )
                        .placeholder(fl!("mixed")),
                    ),
            );

            let mode_part_group = selected_mode_part(mode_group);
            settings.push(
                widget::settings::item::builder(join_set(group_name))
                    .description(fl!("group"))
                    .control(
                        widget::dropdown(
                            Cow::Borrowed(MODE_NAMES.as_slice()),
                            mode_part_group,
                            move |selected| {
                                Message::ShiftPermissions(
                                    None,
                                    MODE_SHIFT_GROUP,
                                    selected.try_into().unwrap(),
                                )
                            },
                        )
                        .placeholder(fl!("mixed")),
                    ),
            );

            let mode_part_other = selected_mode_part(mode_other);
            settings.push(
                widget::settings::item::builder(fl!("other")).control(
                    widget::dropdown(
                        Cow::Borrowed(MODE_NAMES.as_slice()),
                        mode_part_other,
                        move |selected| {
                            Message::ShiftPermissions(
                                None,
                                MODE_SHIFT_OTHER,
                                selected.try_into().unwrap(),
                            )
                        },
                    )
                    .placeholder(fl!("mixed")),
                ),
            );
        }

        if !settings.is_empty() {
            let mut section = widget::settings::section();
            section = section.extend(settings);
            column = column.push(section);
        }

        column.into()
    }
    pub fn view<'a>(
        &'a self,
        key_binds: &'a HashMap<KeyBind, Action>,
        modifiers: &'a Modifiers,
        clipboard_paste_available: bool,
        context_actions: &'a [ContextActionPreset],
    ) -> Element<'a, Message> {
        let view = move |size| {
            widget::id_container(
                self.view_responsive(
                    key_binds,
                    modifiers,
                    size,
                    clipboard_paste_available,
                    context_actions,
                ),
                Id::new(format!(
                    "tab-{}-{}",
                    self.widget_namespace, self.location_title
                )),
            )
            .into()
        };

        #[cfg(feature = "a11y")]
        return mouse_area::MouseArea::new(crate::accessible_responsive::responsive(view))
            .a11y_group(
                self.file_pane_id.clone(),
                fl!("file-pane", title = self.title()),
            )
            .into();
        #[cfg(not(feature = "a11y"))]
        widget::responsive(view).into()
    }

    pub fn subscription(&self, preview: bool) -> Subscription<Message> {
        self.subscription_for_view(preview, true)
    }

    pub(crate) fn subscription_for_view(
        &self,
        preview: bool,
        visible: bool,
    ) -> Subscription<Message> {
        let jobs = usize::from(self.thumb_config.jobs.get()).min(*PREVIEW_WORKERS);
        let visible_items = if visible {
            self.viewport_item_indices()
        } else {
            Vec::new()
        };
        let mut subscriptions = Vec::with_capacity(jobs + 3);

        if let Some(items) = &self.items_opt {
            //TODO: move to function
            let visible_rect = {
                let point = match self.scroll_opt {
                    Some(offset) => Point::new(0.0, offset.y),
                    None => Point::new(0.0, 0.0),
                };
                let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
                Rectangle::new(point, size)
            };

            if self.search.is_none() {
                let mut scheduled = 0;
                for item in visible_items.iter().filter_map(|&index| items.get(index)) {
                    if !needs_child_count(item)
                        || !item
                            .state
                            .rect_opt
                            .get()
                            .is_some_and(|rect| rect.intersects(&visible_rect))
                    {
                        continue;
                    }
                    let Some(path) = item.path_opt().cloned() else {
                        continue;
                    };
                    let id = item.state.button_id.clone();
                    subscriptions.push(Subscription::run_with(
                        ("child-count", path, id),
                        |(_, path, id)| {
                            let path = path.clone();
                            let id = id.clone();
                            stream::channel(
                                1,
                                move |mut output: futures::channel::mpsc::Sender<_>| async move {
                                    let location = Location::Path(path.clone());
                                    let worker_path = path.clone();
                                    let mut requests = StorageRequests::default();
                                    let children = requests
                                        .start()
                                        .run_background(&location, "child-count", move || {
                                            count_directory_children(
                                                &worker_path,
                                                MAX_DIRECTORY_CHILDREN,
                                            )
                                            .ok()
                                            .flatten()
                                        })
                                        .await
                                        .flatten();
                                    let _ = output
                                        .send(Message::DirectoryChildren(id, path, children))
                                        .await;
                                    std::future::pending().await
                                },
                            )
                        },
                    ));
                    scheduled += 1;
                    if scheduled >= VISIBLE_CHILD_COUNT_JOBS {
                        break;
                    }
                }
            }
            let mut scheduled = 0;
            let gallery_index = self.gallery.then_some(self.select_focus).flatten();
            let preview_indices = gallery_index.into_iter().chain(
                visible_items
                    .into_iter()
                    .filter(|&index| Some(index) != gallery_index),
            );
            for (index, item) in
                preview_indices.filter_map(|index| items.get(index).map(|item| (index, item)))
            {
                if !item.state.allow_automatic_preview || item.thumbnail_opt.is_some() {
                    // Skip items that already have a mime type and thumbnail
                    continue;
                }

                if Some(index) != gallery_index
                    && !item
                        .state
                        .rect_opt
                        .get()
                        .is_some_and(|rect| rect.intersects(&visible_rect))
                {
                    continue;
                }

                let Some(path) = item.path_opt().cloned() else {
                    continue;
                };

                let metadata = item.metadata.clone();
                let can_thumbnail = !metadata.is_dir()
                    && match metadata {
                        ItemMetadata::Path { .. } => true,
                        ItemMetadata::Trash {
                            size: TrashItemSize::Bytes(_),
                            ..
                        } => true,
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath { .. } => true,
                        _ => false,
                    };
                if can_thumbnail {
                    let mime = item.mime.clone();
                    let id = item.state.button_id.clone();
                    let source = match &metadata {
                        ItemMetadata::Path { metadata, .. } => {
                            Some(PreviewRevision::from_metadata(metadata))
                        }
                        _ => None,
                    };
                    let max_mb = u64::from(self.thumb_config.max_mem_mb.get());
                    let max_size = u64::from(self.thumb_config.max_size_mb.get());

                    #[derive(Clone)]
                    struct Wrapper {
                        path: PathBuf,
                        id: widget::Id,
                        source: Option<PreviewRevision>,
                        metadata: ItemMetadata,
                        mime: mime::Mime,
                        max_mb: u64,
                        max_size: u64,
                    }

                    impl Hash for Wrapper {
                        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                            self.path.hash(state);
                            self.id.hash(state);
                            self.source.hash(state);
                        }
                    }

                    subscriptions.push(Subscription::run_with(
                        Wrapper {
                            path: path.clone(),
                            id,
                            source,
                            metadata,
                            mime,
                            max_mb,
                            max_size,
                        },
                        |wrapper| {
                            let Wrapper {
                                path,
                                id,
                                source,
                                metadata,
                                mime,
                                max_mb,
                                max_size,
                            } = wrapper.clone();
                            stream::channel(
                                1,
                                move |mut output: futures::channel::mpsc::Sender<_>| async move {
                                    while crate::operation::is_actively_writing_to(&path) {
                                        crate::operation::actively_writing_tick().await;
                                    }

                                    let message = {
                                        let path = path.clone();
                                        #[cfg(feature = "gvfs")]
                                        let dimensions =
                                            if matches!(metadata, ItemMetadata::GvfsPath { .. })
                                                && mime.type_() == mime::IMAGE
                                                && metadata.file_size().is_some_and(|size| {
                                                    size <= max_size * 1000 * 1000
                                                })
                                            {
                                                let permit =
                                                    THUMB_SEMAPHORE.acquire().await.unwrap();
                                                let read_path = path.clone();
                                                tokio::task::spawn_blocking(move || {
                                                    let _permit = permit;
                                                    image::image_dimensions(read_path).ok()
                                                })
                                                .await
                                                .ok()
                                                .flatten()
                                            } else {
                                                None
                                            };
                                        #[cfg(not(feature = "gvfs"))]
                                        let dimensions = None;
                                        let (dedicated, effective_max_mb, effective_jobs) =
                                            dimensions
                                                .map(|(width, height)| {
                                                    should_use_dedicated_worker(
                                                        width,
                                                        height,
                                                        max_mb,
                                                        *PREVIEW_WORKERS,
                                                    )
                                                })
                                                .unwrap_or((false, max_mb, *PREVIEW_WORKERS));
                                        let permits = if dedicated {
                                            *PREVIEW_WORKERS as u32
                                        } else {
                                            1
                                        };
                                        let permit =
                                            THUMB_SEMAPHORE.acquire_many(permits).await.unwrap();

                                        let failed = Message::Thumbnail(
                                            id.clone(),
                                            path.clone(),
                                            source,
                                            ItemThumbnail::NotImage,
                                        );
                                        tokio::task::spawn_blocking(move || {
                                            // The subscription can disappear while decoding.
                                            let _permit = permit;
                                            let start = Instant::now();
                                            let Ok(initial) = PreviewRevision::read(&path) else {
                                                return Some(Message::Thumbnail(
                                                    id,
                                                    path,
                                                    source,
                                                    ItemThumbnail::NotImage,
                                                ));
                                            };
                                            if source.is_some_and(|expected| expected != initial) {
                                                return None;
                                            }
                                            let thumbnail = ItemThumbnail::new(
                                                &path,
                                                metadata,
                                                mime,
                                                THUMBNAIL_SIZE,
                                                effective_max_mb,
                                                effective_jobs,
                                                max_size,
                                            );
                                            log::trace!(
                                                "preview phase=thumbnail worker_us={}",
                                                start.elapsed().as_micros()
                                            );
                                            PreviewRevision::read(&path)
                                                .is_ok_and(|current| current == initial)
                                                .then_some(Message::Thumbnail(
                                                    id, path, source, thumbnail,
                                                ))
                                        })
                                        .await
                                        .unwrap_or(Some(failed))
                                    };

                                    if let Some(message) = message {
                                        let _ = output.send(message).await;
                                    }

                                    std::future::pending().await
                                },
                            )
                        },
                    ));
                    scheduled += 1;
                }

                if scheduled >= jobs {
                    break;
                }
            }

            if preview {
                // Load directory size for selected items

                let mut selected_items: Vec<&Item> = items
                    .iter()
                    .filter(|item| {
                        item.state.selected && matches!(item.dir_size, DirSize::Calculating(_))
                    })
                    .take(1)
                    .collect();

                if selected_items.is_empty()
                    && let Some(p) = self.parent_item_opt.as_ref()
                {
                    selected_items.push(p)
                }
                for item in selected_items {
                    // Item must have a path
                    if let Some(path) = item.path_opt().cloned() {
                        // Item must be calculating directory size
                        if let DirSize::Calculating(controller) = &item.dir_size {
                            struct Wrapper {
                                path: PathBuf,
                                controller: Controller,
                            }
                            impl Hash for Wrapper {
                                fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                                    self.path.hash(state);
                                }
                            }
                            subscriptions.push(Subscription::run_with(
                                Wrapper {
                                    path: path.clone(),
                                    controller: controller.clone(),
                                },
                                |Wrapper { path, controller }| {
                                    let path = path.clone();
                                    let controller = controller.clone();
                                    stream::channel(
                                        1,
                                        |mut output: futures::channel::mpsc::Sender<_>| async move {
                                            let message = {
                                                let mut requests = StorageRequests::default();
                                                let request = requests.start();
                                                let worker_request = request.clone();
                                                let location = Location::Path(path.clone());
                                                let worker_path = path.clone();
                                                let result = request
                                                    .run_background(
                                                        &location,
                                                        "directory-size",
                                                        move || {
                                                            calculate_dir_size(
                                                                &worker_path,
                                                                &controller,
                                                                &worker_request,
                                                            )
                                                        },
                                                    )
                                                    .await;
                                                let Some(result) = result else {
                                                    return;
                                                };
                                                let size = match result {
                                                    Ok(size) => DirSize::Directory(size),
                                                    Err(error) => DirSize::Error(error.to_string()),
                                                };
                                                Message::DirectorySize(path.clone(), size)
                                            };

                                            match output.send(message).await {
                                                Ok(()) => {}
                                                Err(err) => {
                                                    log::warn!(
                                                        "failed to send directory size for {}: {}",
                                                        path.display(),
                                                        err
                                                    );
                                                }
                                            }

                                            std::future::pending().await
                                        },
                                    )
                                },
                            ));
                        }
                    }
                }
            }
        }

        if let Some(search) = &self.search
            && search.phase == SearchPhase::Scanning
        {
            subscriptions.push(Subscription::run_with(search.run.clone(), |run| {
                let run = run.clone();
                stream::channel(
                    1,
                    move |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        let (sender, mut receiver) = watch::channel(None);
                        let consume = async move {
                            while receiver.changed().await.is_ok() {
                                let update = receiver.borrow_and_update().clone();
                                if let Some(update) = update
                                    && output.send(Message::SearchResults(update)).await.is_err()
                                {
                                    break;
                                }
                            }
                        };
                        futures::future::join(run.start(sender), consume).await;
                    },
                )
            }));
        }

        if let Some(path) = self
            .edit_location
            .as_ref()
            .and_then(|x| x.location.path_opt())
            .cloned()
        {
            subscriptions.push(Subscription::run_with(
                ("tab_complete", path.clone()),
                |(_, path)| {
                    let path = path.clone();
                    stream::channel(
                        1,
                        |mut output: futures::channel::mpsc::Sender<_>| async move {
                            let message = {
                                let path = path.clone();
                                let location =
                                    Location::Path(path.parent().unwrap_or(&path).to_owned());
                                let mut state = StorageRequests::default();
                                state
                                    .start()
                                    .run_background(&location, "autocomplete", move || {
                                        let completions = tab_complete(&path).unwrap_or_default();
                                        Message::TabComplete(path, completions)
                                    })
                                    .await
                            };

                            if let Some(message) = message {
                                let _ = output.send(message).await;
                            }
                        },
                    )
                },
            ));
        }

        Subscription::batch(subscriptions)
    }

    const fn format_time(&self, time: SystemTime) -> FormatTime<'_> {
        format_time(time, &self.date_time_formatter, &self.time_formatter)
    }

    fn on_drag(&self, rect_opt: Option<Rectangle>) -> Option<Message> {
        let rect = rect_opt?;
        // We only want to publish a drag message if the overlapped items of the drag rect change,
        // otherwise a view rebuild is triggered on every drag event.
        let changed = self.items_opt.as_ref().is_some_and(|items| {
            items.iter().any(|item| {
                let overlaps = item
                    .state
                    .rect_opt
                    .get()
                    .is_some_and(|r| r.intersects(&rect));
                overlaps != item.state.overlaps_drag_rect
            })
        });
        changed.then_some(Message::Drag(Some(rect)))
    }
}

pub(crate) fn search_header_button<'a, M: Clone + 'static>(
    action: Option<M>,
    close: bool,
) -> Element<'a, M> {
    let label = if close {
        fl!("search-close")
    } else if action.is_some() {
        fl!("search-input")
    } else {
        fl!("search-unsupported")
    };
    let icon = widget::tooltip(
        widget::icon::from_name("system-search-symbolic").size(16),
        widget::text::body(label.clone()),
        widget::tooltip::Position::Bottom,
    );
    let button = widget::button::custom(icon)
        .on_press_maybe(action)
        .padding(8)
        .class(theme::Button::Icon)
        .selected(close);
    #[cfg(feature = "a11y")]
    let button = button.name(label);
    button.into()
}

pub fn respond_to_scroll_direction(delta: ScrollDelta, modifiers: &Modifiers) -> Option<Message> {
    if !modifiers.control() {
        return None;
    }

    let delta_y = match delta {
        ScrollDelta::Lines { y, .. } => y,
        ScrollDelta::Pixels { y, .. } => y,
    };

    if delta_y > 0.0 {
        return Some(Message::ZoomIn);
    }

    if delta_y < 0.0 {
        return Some(Message::ZoomOut);
    }

    None
}

pub fn text_editor_class(
    theme: &cosmic::Theme,
    status: cosmic::widget::text_editor::Status,
) -> cosmic::iced::widget::text_editor::Style {
    let cosmic = theme.cosmic();
    let container = theme.current_container();

    let mut background: cosmic::iced::Color = container.component.base.into();
    background.a = 0.25;
    let selection = cosmic.accent.base.into();
    let value = cosmic.palette.neutral_9.into();
    let mut placeholder = cosmic.palette.neutral_9;
    placeholder.alpha = 0.7;
    let placeholder = placeholder.into();

    match status {
        cosmic::iced::widget::text_editor::Status::Active
        | cosmic::iced::widget::text_editor::Status::Disabled => {
            cosmic::iced::widget::text_editor::Style {
                background: background.into(),
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_m.into(),
                    width: 2.0,
                    color: container.component.divider.into(),
                },
                placeholder,
                value,
                selection,
            }
        }
        cosmic::iced::widget::text_editor::Status::Hovered
        | cosmic::iced::widget::text_editor::Status::Focused { .. } => {
            cosmic::iced::widget::text_editor::Style {
                background: background.into(),
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_m.into(),
                    width: 2.0,
                    color: cosmic::iced::Color::from(cosmic.accent.base),
                },
                placeholder,
                value,
                selection,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::{fs, io};

    use cosmic::iced::mouse::ScrollDelta;
    use cosmic::iced::runtime::keyboard::Modifiers;
    use cosmic::widget;
    use log::{debug, trace};
    use mime_guess::mime;
    use tempfile::TempDir;
    use test_log::test;

    use super::{ItemMetadata, ItemThumbnail, Location, Message, Tab, respond_to_scroll_direction};
    use crate::app::test_utils::{
        NAME_LEN, NUM_DIRS, NUM_FILES, NUM_HIDDEN, NUM_NESTED, assert_eq_tab_path, empty_fs,
        eq_path_item, filter_dirs, read_dir_sorted, simple_fs, tab_click_new,
    };
    use crate::config::{IconSizes, TabConfig, ThumbCfg};
    use crate::scan::scan_path;

    async fn navigation_commands(tab: &mut Tab, message: Message) -> Vec<super::Command> {
        use cosmic::iced::futures::StreamExt;
        use cosmic::iced::runtime::{Action, task};

        let mut outcomes = Vec::new();
        for command in tab.update(message, Modifiers::empty()) {
            if let super::Command::Iced(task_wrapper) = command {
                if let Some(mut responses) = task::into_stream(task_wrapper.0) {
                    while let Some(action) = responses.next().await {
                        if let Action::Output(message) = action {
                            outcomes.extend(tab.update(message, Modifiers::empty()));
                        }
                    }
                }
            } else {
                outcomes.push(command);
            }
        }
        outcomes
    }

    #[test]
    fn breadcrumb_commands_use_the_clicked_ancestor() -> io::Result<()> {
        use super::{AbsoluteOffset, Command, LocationMenuAction, PreviewKind};
        use cosmic::widget::menu::action::MenuAction;

        let fixture = tempfile::tempdir()?;
        let parent = fixture.path().join("parent");
        let child = parent.join("child");
        fs::create_dir_all(&child)?;
        let mut tab = Tab::new(
            Location::Path(child),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.scroll_opt = Some(AbsoluteOffset { x: 0.0, y: 0.0 });
        for action in [
            LocationMenuAction::OpenInNewTab(1),
            LocationMenuAction::OpenInNewWindow(1),
            LocationMenuAction::Preview(1),
            LocationMenuAction::AddToSidebar(1),
        ] {
            let commands = tab.update(action.message(), Modifiers::empty());
            let selected = match (action, commands.as_slice()) {
                (LocationMenuAction::OpenInNewTab(_), [Command::OpenInNewTab(path)])
                | (LocationMenuAction::OpenInNewWindow(_), [Command::OpenInNewWindow(path)])
                | (LocationMenuAction::AddToSidebar(_), [Command::AddToSidebar(path)]) => path,
                (LocationMenuAction::Preview(_), [Command::Preview(PreviewKind::Custom(item))]) => {
                    item.0
                        .path_opt()
                        .expect("preview should address the ancestor")
                }
                _ => panic!("unexpected breadcrumb commands for {action:?}: {commands:?}"),
            };
            assert_eq!(selected, &parent);
        }
        let missing = LocationMenuAction::OpenInNewTab(usize::MAX).message();
        assert!(tab.update(missing, Modifiers::empty()).is_empty());
        Ok(())
    }

    #[test]
    fn scroll_anchor_follows_a_surviving_item_and_rejects_a_replacement() -> io::Result<()> {
        use super::{AbsoluteOffset, ItemLayout, Size};

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("folder");
        fs::create_dir(&root)?;
        for index in 0..20 {
            fs::write(root.join(format!("file-{index:02}")), "")?;
        }
        let make_tab = |row_height| {
            let mut tab = Tab::new(
                Location::Path(root.clone()),
                TabConfig::default(),
                ThumbCfg::default(),
                None,
                widget::Id::unique(),
                None,
            );
            tab.set_items(scan_path(&root, IconSizes::default()));
            let order = tab.visible_indices().unwrap();
            tab.item_view_size_opt.set(Some(Size::new(120.0, 80.0)));
            tab.place_items(
                ItemLayout::List {
                    inset: 0.0,
                    width: 120.0,
                    height: row_height,
                },
                &order,
                tab.items_opt().unwrap(),
            );
            tab
        };
        let mut tab = make_tab(20.0);
        tab.scroll_opt = Some(AbsoluteOffset { x: 0.0, y: 108.0 });
        let anchor = tab.capture_scroll_anchor().unwrap();
        assert_eq!(anchor.item.path(), root.join("file-05"));

        fs::write(root.join("aa-insert-a"), "")?;
        fs::write(root.join("aa-insert-b"), "")?;
        let mut reopened = make_tab(24.0);
        reopened.restore_scroll_anchor(Some(anchor.clone()));
        let commands = reopened.update(Message::RestoreScrollAnchor, Modifiers::empty());
        assert_eq!(reopened.scroll_opt.unwrap().y, 7.0 * 25.0 + 3.0);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, super::Command::Iced(_)))
        );
        assert!(reopened.selected_locations().is_empty());

        fs::rename(anchor.item.path(), fixture.path().join("old-file"))?;
        fs::write(anchor.item.path(), "replacement")?;
        let mut reopened = make_tab(24.0);
        assert!(reopened.scroll_anchor_offset(&anchor).is_none());
        reopened.restore_scroll_anchor(Some(anchor));
        reopened.update(Message::RestoreScrollAnchor, Modifiers::empty());
        assert_eq!(reopened.scroll_opt.unwrap().y, 0.0);
        assert!(reopened.selected_locations().is_empty());
        Ok(())
    }

    #[test]
    fn folder_filter_is_local_scoped_and_visible_selection_remains_safe() -> io::Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().to_path_buf();
        fs::write(root.join("budget.ods"), "")?;
        fs::write(root.join("report.txt"), "")?;
        fs::create_dir(root.join("nested"))?;
        fs::write(root.join("nested/budget.ods"), "")?;

        let home = Location::Path(root.clone());
        let mut tab = Tab::new(
            home.clone(),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.set_items(scan_path(&root, IconSizes::default()));
        let sort = tab.sort_options();
        assert_eq!(tab.visible_indices().unwrap().len(), 3);
        let modifiers = Modifiers::empty();

        tab.update(Message::FolderFilterActivate, modifiers);
        tab.update(Message::FolderFilterInput("budget".into()), modifiers);
        tab.update(Message::SelectAll, modifiers);
        assert_eq!(
            tab.selected_locations(),
            vec![Location::Path(root.join("budget.ods"))]
        );
        assert_eq!(tab.sort_options(), sort);
        assert_eq!(tab.visible_indices().unwrap().len(), 1);
        assert!(tab.search_status().is_none());

        let report = tab
            .items_opt()
            .unwrap()
            .iter()
            .position(|item| item.name == "report.txt")
            .unwrap();
        tab.update(Message::DoubleClick(Some(report)), modifiers);
        assert_eq!(tab.location, home);
        assert!(!tab.items_opt().unwrap()[report].state.selected);
        tab.select_paths(vec![root.join("report.txt")]);
        assert!(tab.selected_locations().is_empty());

        tab.update(Message::FolderFilterClear, modifiers);
        assert!(
            tab.items_opt()
                .unwrap()
                .iter()
                .all(|item| tab.item_matches_filter(item))
        );
        assert_eq!(tab.items_opt().unwrap().len(), 3);
        assert_eq!(tab.visible_indices().unwrap().len(), 3);

        tab.update(Message::FolderFilterActivate, modifiers);
        tab.update(Message::FolderFilterInput("absent".into()), modifiers);
        tab.change_location(&Location::Path(root.join("nested")), None);
        assert!(!tab.folder_filter_active());
        Ok(())
    }

    #[test]
    fn clearing_folder_filter_restores_the_same_row_after_rescan_sort_and_resize() -> io::Result<()>
    {
        use super::{AbsoluteOffset, HeadingOptions, ItemLayout, Size};

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().to_path_buf();
        for index in 0..40 {
            fs::write(root.join(format!("entry-{index:02}")), "")?;
        }
        let mut tab = Tab::new(
            Location::Path(root.to_path_buf()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let place = |tab: &Tab, width, height| {
            let layout = ItemLayout::List {
                inset: 0.0,
                width,
                height,
            };
            tab.item_view_size_opt.set(Some(Size::new(width, 80.0)));
            tab.place_items(
                layout,
                &tab.visible_indices().unwrap(),
                tab.items_opt().unwrap(),
            );
        };
        tab.set_items(scan_path(&root, IconSizes::default()));
        place(&tab, 120.0, 20.0);
        tab.scroll_opt = Some(AbsoluteOffset {
            x: 0.0,
            y: 5.0 * 21.0 + 3.0,
        });
        let modifiers = Modifiers::empty();
        tab.update(Message::FolderFilterActivate, modifiers);
        tab.update(Message::FolderFilterInput("entry-20".into()), modifiers);
        fs::write(root.join("first-arrival"), "")?;
        tab.set_items(scan_path(&root, IconSizes::default()));
        tab.update(Message::SetSort(HeadingOptions::Name, false), modifiers);
        place(&tab, 80.0, 24.0);
        assert_eq!(tab.visible_indices().unwrap().len(), 1);

        tab.update(Message::FolderFilterClear, modifiers);
        place(&tab, 80.0, 24.0);
        tab.update(Message::RestoreScrollAnchor, modifiers);
        assert_eq!(tab.scroll_opt.unwrap().y, 35.0 * 25.0 + 3.0);
        assert!(tab.selected_locations().is_empty());
        Ok(())
    }

    #[test]
    fn search_presentation_identifies_parents_without_claiming_a_relevance_column_sort()
    -> io::Result<()> {
        use std::time::Instant;

        use crate::item::item_from_path;
        use crate::location::SearchLocation;

        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let nested = root.join("Finance");
        fs::create_dir(&nested)?;
        let first = root.join("résumé-final.odt");
        let second = nested.join("résumé-final.odt");
        let standalone = root.join("résumé-original.odt");
        for path in [&first, &second, &standalone] {
            fs::write(path, "")?;
        }
        let mut tab = Tab::new(
            Location::Search(
                SearchLocation::Path(root.to_path_buf()),
                "résumé".into(),
                false,
                Instant::now(),
            ),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.set_items(
            [&first, &second, &standalone]
                .into_iter()
                .map(|path| item_from_path(path.clone(), IconSizes::default()).unwrap())
                .collect(),
        );
        let items = tab.items_opt().unwrap();
        assert!(tab.search_parent_caption(&items[0]).is_some());
        assert_eq!(
            tab.search_parent_caption(&items[1]).as_deref(),
            Some("Finance")
        );
        assert!(tab.search_parent_caption(&items[2]).is_none());
        assert_eq!(
            Tab::search_result_parent(&items[1]),
            Some(nested.display().to_string())
        );

        assert!(tab.list_heading_sort().is_none());
        tab.update(
            Message::SearchSort(super::SearchOrder::Name),
            Modifiers::empty(),
        );
        assert_eq!(
            tab.list_heading_sort(),
            Some((super::HeadingOptions::Name, true))
        );
        tab.update(
            Message::SearchSort(super::SearchOrder::Modified),
            Modifiers::empty(),
        );
        assert_eq!(
            tab.list_heading_sort(),
            Some((super::HeadingOptions::Modified, false))
        );
        Ok(())
    }

    #[test]
    fn queued_search_click_targets_the_same_file_after_ranked_rows_move() -> io::Result<()> {
        use std::sync::Arc;
        use std::time::Instant;

        use crate::item::item_from_path;
        use crate::location::SearchLocation;
        use crate::search_match::{MatchQuality, RankKey};

        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let original = root.join("report-draft.txt");
        let later = root.join("report");
        fs::write(&original, "")?;
        fs::write(&later, "")?;
        let mut tab = Tab::new(
            Location::Search(
                SearchLocation::Path(root.to_path_buf()),
                "report".into(),
                false,
                Instant::now(),
            ),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let generation = tab.search.as_ref().unwrap().run.generation;
        let click = Message::SearchRow(
            Arc::new(super::SearchRowKey {
                generation,
                path: original.clone(),
            }),
            super::SearchRowInteraction::Click,
        );
        // The exact match reached first position after this click was queued.
        tab.set_items(vec![
            item_from_path(later.clone(), IconSizes::default()).unwrap(),
            item_from_path(original.clone(), IconSizes::default()).unwrap(),
        ]);
        tab.search.as_mut().unwrap().rows = vec![
            RankKey::new(later, MatchQuality::ExactName, None),
            RankKey::new(original.clone(), MatchQuality::Prefix, None),
        ];

        assert_eq!(tab.click_index(&click), Some(1));
        tab.update(click.clone(), Modifiers::empty());
        assert_eq!(tab.selected_locations(), vec![Location::Path(original)]);

        tab.update(Message::SearchSubmit, Modifiers::empty());
        assert_eq!(tab.click_index(&click), None);
        tab.update(click, Modifiers::empty());
        assert!(tab.selected_locations().is_empty());
        Ok(())
    }

    #[test]
    fn search_generations_reject_late_updates_after_returning_to_the_same_query() -> io::Result<()>
    {
        use std::sync::Arc;
        use std::time::Instant;

        use crate::location::SearchLocation;
        use crate::scan::{SearchPhase, SearchSource, SearchUpdate};

        let temporary = tempfile::tempdir()?;
        let scope = SearchLocation::Path(temporary.path().to_path_buf());
        let search_a = Location::Search(scope.clone(), "a".into(), false, Instant::now());
        let search_b = Location::Search(scope, "b".into(), false, Instant::now());
        let mut tab = Tab::new(
            search_a.clone(),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let first = tab.search.as_ref().unwrap().run.generation;
        tab.change_location(&search_b, None);
        let second = tab.search.as_ref().unwrap().run.generation;
        tab.change_location(&search_a, None);
        let third = tab.search.as_ref().unwrap().run.generation;
        assert!(first < second && second < third);

        let done = |generation| {
            Message::SearchResults(Arc::new(SearchUpdate {
                generation,
                phase: SearchPhase::Complete,
                source: SearchSource::Direct,
                rows: Vec::new(),
                matched: 15,
                excluded_mounts: 0,
                has_more: false,
                directory_identity: None,
            }))
        };

        tab.update(done(first), Modifiers::empty());
        tab.update(done(second), Modifiers::empty());
        let status = tab.search_status().unwrap();
        assert_eq!(status.phase, SearchPhase::Scanning);
        assert_eq!(status.matched, 0);

        tab.update(Message::SearchStop, Modifiers::empty());
        tab.update(done(third), Modifiers::empty());
        let status = tab.search_status().unwrap();
        assert_eq!(status.phase, SearchPhase::Stopped);
        assert_eq!(status.matched, 0);

        tab.update(Message::SearchSubmit, Modifiers::empty());
        let fourth = tab.search.as_ref().unwrap().run.generation;
        assert!(fourth > third);
        tab.update(done(fourth), Modifiers::empty());
        let status = tab.search_status().unwrap();
        assert_eq!(status.phase, SearchPhase::Complete);
        assert_eq!(status.matched, 15);
        Ok(())
    }

    #[test]
    fn only_unavailable_path_searches_block_location_actions() {
        use std::sync::Arc;
        use std::time::Instant;

        use crate::location::SearchLocation;
        use crate::scan::{SearchPhase, SearchSource, SearchUpdate};

        let scope = SearchLocation::Path(PathBuf::from("/search-root"));
        let location = Location::Search(scope, "name".into(), false, Instant::now());
        let mut tab = Tab::new(
            location.clone(),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );

        for (phase, blocked) in [
            (SearchPhase::Unavailable, true),
            (SearchPhase::Inaccessible, true),
            (SearchPhase::Partial, false),
            (SearchPhase::Stopped, false),
        ] {
            tab.change_location(&Location::Path(PathBuf::from("/another-root")), None);
            tab.change_location(&location, None);
            tab.update(Message::SearchSubmit, Modifiers::empty());
            assert_eq!(tab.search_status().unwrap().phase, SearchPhase::Scanning);
            let generation = tab.search.as_ref().unwrap().run.generation;
            tab.update(
                Message::SearchResults(Arc::new(SearchUpdate {
                    generation,
                    phase,
                    source: SearchSource::Direct,
                    rows: Vec::new(),
                    matched: 0,
                    excluded_mounts: 0,
                    has_more: false,
                    directory_identity: None,
                })),
                Modifiers::empty(),
            );
            assert_eq!(tab.search_status().unwrap().phase, phase);
            assert_eq!(tab.has_unavailable_path_search(), blocked);
        }

        tab.change_location(&Location::Path(PathBuf::from("/another-root")), None);
        assert!(!tab.has_unavailable_path_search());
        let recents = Location::Search(
            SearchLocation::Recents,
            "name".into(),
            false,
            Instant::now(),
        );
        tab.change_location(&recents, None);
        tab.search.as_mut().unwrap().phase = SearchPhase::Unavailable;
        assert!(!tab.has_unavailable_path_search());
    }

    #[test]
    fn unavailable_path_search_blocks_location_actions_until_retry_verifies_the_root()
    -> io::Result<()> {
        use super::{SearchPhase, SearchSource, SearchUpdate};
        use crate::location::SearchLocation;
        use crate::storage::DirectoryIdentity;
        use std::time::Instant;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("search-root");
        fs::create_dir(&root)?;
        let identity = |path: &PathBuf| {
            DirectoryIdentity::from_metadata(path, &path.metadata().unwrap()).unwrap()
        };
        let expected = identity(&root);
        let original_folder = fixture.path().join("original");
        fs::rename(&root, &original_folder)?;
        fs::create_dir(&root)?;
        let replacement = identity(&root);
        assert_ne!(expected, replacement);

        let location = |term: &str| {
            Location::Search(
                SearchLocation::Path(root.clone()),
                term.into(),
                false,
                Instant::now(),
            )
        };
        let mut tab = Tab::new(
            location("first"),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let generation = |tab: &Tab| tab.search.as_ref().unwrap().run.generation;
        let deliver = |tab: &mut Tab, generation, phase, directory_identity| {
            tab.apply_search_update(&SearchUpdate {
                generation,
                phase,
                source: SearchSource::Direct,
                rows: Vec::new(),
                matched: 0,
                excluded_mounts: 0,
                has_more: false,
                directory_identity,
            });
        };
        tab.directory_identity = Some(expected.clone());
        tab.update(Message::SearchSubmit, Modifiers::empty());
        let original = generation(&tab);
        deliver(&mut tab, original, SearchPhase::Unavailable, None);
        assert!(tab.has_unavailable_path_search());

        tab.update(Message::SearchSubmit, Modifiers::empty());
        assert_eq!(tab.search_status().unwrap().phase, SearchPhase::Scanning);
        deliver(
            &mut tab,
            original,
            SearchPhase::Complete,
            Some(expected.clone()),
        );
        assert!(tab.has_unavailable_path_search());
        tab.update(Message::SearchStop, Modifiers::empty());
        assert!(tab.has_unavailable_path_search());

        tab.change_location(&location(""), None);
        assert!(tab.has_unavailable_path_search());
        tab.change_location(&location("edited"), None);
        let retry = generation(&tab);
        deliver(&mut tab, retry, SearchPhase::Scanning, Some(replacement));
        assert!(tab.has_unavailable_path_search());
        assert_eq!(tab.directory_identity.as_ref(), Some(&expected));

        fs::remove_dir(&root)?;
        fs::rename(original_folder, &root)?;
        assert_eq!(identity(&root), expected);
        deliver(
            &mut tab,
            retry,
            SearchPhase::Scanning,
            Some(expected.clone()),
        );
        assert!(!tab.has_unavailable_path_search());
        deliver(&mut tab, retry, SearchPhase::Inaccessible, Some(expected));
        assert!(tab.has_unavailable_path_search());
        tab.change_location(&Location::Path(fixture.path().to_path_buf()), None);
        assert!(!tab.has_unavailable_path_search());
        Ok(())
    }

    #[test]
    fn search_returns_focus_to_the_same_item_after_rescanning() -> io::Result<()> {
        use std::time::Instant;

        use crate::location::SearchLocation;

        let folder = tempfile::tempdir()?;
        let root = folder.path().to_path_buf();
        let first = root.join("focused.txt");
        let other = root.join("other.txt");
        fs::write(&first, "original")?;
        fs::write(&other, "another file")?;
        let mut tab = Tab::new(
            Location::Path(root.clone()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let search = Location::Search(
            SearchLocation::Path(root.clone()),
            "name".into(),
            false,
            Instant::now(),
        );
        let item_id = |tab: &Tab| {
            tab.items_opt()
                .unwrap()
                .iter()
                .find(|item| item.path_opt() == Some(&first))
                .unwrap()
                .state
                .button_id
                .clone()
        };
        tab.set_items(scan_path(&root, IconSizes::default()));
        tab.select_paths(vec![first.clone(), other]);
        let original_id = item_id(&tab);
        tab.remember_search_origin(Some(original_id.clone()));
        tab.change_location(&search, None);
        let selection = tab.leave_search().unwrap();
        assert_eq!(selection.len(), 2);
        tab.set_items(scan_path(&root, IconSizes::default()));
        tab.select_paths(selection);
        let new_id = item_id(&tab);
        assert_ne!(new_id, original_id);
        assert_eq!(tab.take_search_return_focus(), Some(new_id.clone()));
        assert_eq!(tab.select_focus_id(), Some(new_id.clone()));

        tab.remember_search_origin(Some(new_id));
        tab.change_location(&search, None);
        fs::rename(&first, root.join("original.txt"))?;
        fs::write(&first, "replacement")?;
        assert!(tab.leave_search().is_some());
        tab.set_items(scan_path(&root, IconSizes::default()));
        assert_eq!(tab.take_search_return_focus(), None);
        Ok(())
    }

    // Boilerplate for tab tests. Checks if simulated clicks selected items.
    fn tab_selects_item(
        clicks: &[usize],
        modifiers: Modifiers,
        expected_selected: &[bool],
    ) -> io::Result<()> {
        let (_fs, mut tab) = tab_click_new(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;

        // Simulate clicks by triggering Message::Click
        for &click in clicks {
            debug!("Emitting Message::Click(Some({click})) with modifiers: {modifiers:?}");
            tab.update(Message::Click(Some(click)), modifiers);
        }

        let items = tab
            .items_opt
            .as_deref()
            .expect("tab should be populated with items");

        for (i, (&expected, actual)) in expected_selected.iter().zip(items).enumerate() {
            assert_eq!(
                expected,
                actual.state.selected,
                "expected index {i} to be {}",
                if expected {
                    "selected but it was deselected"
                } else {
                    "deselected but it was selected"
                }
            );
        }

        Ok(())
    }

    async fn tab_history() -> io::Result<(TempDir, Tab, Vec<PathBuf>)> {
        let fs = simple_fs(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();
        let mut tab = Tab::new(
            Location::Path(path.into()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );

        // All directories (simple_fs only produces one nested layer)
        let dirs: Vec<PathBuf> = {
            let top_level = filter_dirs(path)?;
            let mut result = Vec::new();
            for dir in top_level {
                let nested_dirs = filter_dirs(&dir)?;
                result.push(dir);
                result.extend(nested_dirs);
            }
            result
        };
        assert!(
            dirs.len() == NUM_DIRS + NUM_DIRS * NUM_NESTED,
            "Sanity check: Have {} dirs instead of {}",
            dirs.len(),
            NUM_DIRS + NUM_DIRS * NUM_NESTED
        );

        debug!("Building history by emitting Message::Location");
        for dir in &dirs {
            debug!(
                "Emitting Message::Location(Location::Path(\"{}\"))",
                dir.display()
            );
            navigation_commands(&mut tab, Message::Location(Location::Path(dir.clone()))).await;
        }
        trace!("Tab history: {:?}", tab.history);

        Ok((fs, tab, dirs))
    }

    #[test]
    fn scan_path_succeeds_on_valid_path() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, NUM_HIDDEN, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        // Read directory entries and sort as cosmic-files does
        let entries = read_dir_sorted(path)?;

        debug!("Calling scan_path(\"{}\")", path.display());
        let actual = scan_path(&path.to_owned(), IconSizes::default());

        // scan_path shouldn't skip any entries
        assert_eq!(entries.len(), actual.len());

        // Correct files should be scanned
        assert!(
            entries
                .into_iter()
                .zip(actual.into_iter())
                .all(|(path, item)| eq_path_item(&path, &item))
        );

        Ok(())
    }

    #[test]
    fn scan_path_returns_empty_vec_for_invalid_path() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        // A nonexisting path within the temp dir
        let invalid_path = path.join("ferris");
        assert!(!invalid_path.exists());

        debug!("Calling scan_path(\"{}\")", invalid_path.display());
        let actual = scan_path(&invalid_path, IconSizes::default());

        assert!(actual.is_empty());

        Ok(())
    }

    #[test]
    fn scan_path_empty_dir_returns_empty_vec() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        debug!("Calling scan_path(\"{}\")", path.display());
        let actual = scan_path(&path.to_owned(), IconSizes::default());

        assert_eq!(0, path.read_dir()?.count());
        assert!(actual.is_empty());

        Ok(())
    }

    #[tokio::test]
    async fn tab_location_changes_location() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        // Next directory in temp directory
        // This does not have to be sorted
        let next_dir = filter_dirs(path)?
            .next()
            .expect("temp directory should have at least one directory");

        let mut tab = Tab::new(
            Location::Path(path.to_owned()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        debug!(
            "Emitting Message::Location(Location::Path(\"{}\"))",
            next_dir.display()
        );
        navigation_commands(
            &mut tab,
            Message::Location(Location::Path(next_dir.clone())),
        )
        .await;

        // Validate that the tab's path updated
        // NOTE: `items_opt` is set to None with Message::Location so this ONLY checks for equal paths
        // If item contents are NOT None then this needs to be reevaluated for correctness
        assert_eq_tab_path(&tab, &next_dir);
        assert!(
            tab.items_opt.is_none(),
            "Tab's `items` is not None which means this test needs to be updated"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn navigation_resolves_a_directory_symlink_and_selects_a_typed_file() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let directory = fixture.path().join("real");
        fs::create_dir(&directory)?;
        let file = directory.join("report.txt");
        fs::write(&file, [])?;
        let link = fixture.path().join("alias");
        symlink(&directory, &link)?;

        let mut tab = Tab::new(
            Location::Path(fixture.path().to_owned()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        navigation_commands(&mut tab, Message::Location(Location::Path(link))).await;
        assert_eq_tab_path(&tab, &directory);

        tab.update(
            Message::EditLocation(Some(Location::Path(file.clone()).into())),
            Modifiers::empty(),
        );
        let outcomes = navigation_commands(&mut tab, Message::EditLocationSubmit).await;
        assert!(outcomes.iter().any(|outcome| matches!(
            outcome,
            super::Command::ChangeLocation(_, Location::Path(path), Some(selection))
                if path == &directory && selection == &[file.clone()]
        )));
        Ok(())
    }

    #[test]
    fn listing_keeps_sort_cache_when_visibility_changes() -> io::Result<()> {
        use std::sync::Arc;

        let temp = tempfile::tempdir()?;
        fs::write(temp.path().join("visible"), [])?;
        fs::write(temp.path().join(".hidden-file"), [])?;
        let mut tab = Tab::new(
            Location::Path(temp.path().to_owned()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.set_items(scan_path(&temp.path().to_owned(), IconSizes::default()));
        let sorted = tab.sorted_indices().unwrap();
        assert_eq!(sorted.len(), 2);
        tab.config.show_hidden = false;
        assert_eq!(tab.visible_indices().unwrap().len(), 1);
        tab.config.show_hidden = true;
        assert_eq!(tab.visible_indices().unwrap().len(), 2);
        assert!(Arc::ptr_eq(&sorted, &tab.sorted_indices().unwrap()));
        tab.sort_direction = !tab.sort_direction;
        let reversed = tab.sorted_indices().unwrap();
        assert_eq!(sorted[0], reversed[1]);
        assert!(!Arc::ptr_eq(&sorted, &reversed));
        Ok(())
    }

    #[test]
    fn drag_payload_tracks_preselection_across_release_and_is_invalidated_by_replacement()
    -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = temp.path().to_owned();
        let paths = [
            directory.join("first"),
            directory.join("middle"),
            directory.join("third"),
        ];
        for path in &paths {
            fs::write(path, [])?;
        }
        let mut tab = Tab::new(
            Location::Path(directory.clone()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.set_items(scan_path(&directory, IconSizes::default()));
        let indices = tab.visible_indices().unwrap();
        let first = indices[0];
        let third = indices[2];

        tab.update(Message::Click(Some(first)), Modifiers::empty());
        assert_eq!(tab.drag_paths.as_deref(), Some(&paths[..1]));
        let selected = tab.drag_paths.clone().unwrap();
        tab.update(Message::ClickRelease(Some(first)), Modifiers::empty());
        assert!(std::sync::Arc::ptr_eq(
            &selected,
            tab.drag_paths.as_ref().unwrap()
        ));
        assert!(tab.clicked.is_none());

        tab.update(Message::Click(Some(third)), Modifiers::CTRL);
        assert_eq!(
            tab.drag_paths.as_deref(),
            Some(&[paths[0].clone(), paths[2].clone()][..])
        );
        tab.update(Message::DragEnd, Modifiers::empty());
        assert!(tab.clicked.is_none());
        assert_eq!(tab.drag_paths.as_ref().unwrap().len(), 2);

        tab.update(Message::Click(Some(first)), Modifiers::empty());
        tab.update(Message::ClickRelease(Some(first)), Modifiers::empty());
        assert_eq!(tab.drag_paths.as_deref(), Some(&paths[..1]));
        tab.update(Message::Click(Some(third)), Modifiers::SHIFT);
        let captured = tab.drag_paths.clone().unwrap();
        assert_eq!(captured.as_ref(), &paths);
        tab.set_items(scan_path(&directory, IconSizes::default()));
        assert!(tab.drag_paths.is_none());
        assert_eq!(captured.as_ref(), &paths);
        Ok(())
    }

    #[test]
    fn listing_refresh_preserves_selection_and_focus_by_location() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::write(&first, [])?;
        fs::write(&second, [])?;
        let mut tab = Tab::new(
            Location::Path(temp.path().to_owned()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.set_items(scan_path(&temp.path().to_owned(), IconSizes::default()));
        let items = tab.items_opt.as_mut().unwrap();
        let first_index = items
            .iter()
            .position(|item| item.path_opt() == Some(&first))
            .unwrap();
        let second_index = items
            .iter()
            .position(|item| item.path_opt() == Some(&second))
            .unwrap();
        items[first_index].state.selected = true;
        items[second_index].state.highlighted = true;
        tab.select_focus = Some(first_index);
        tab.select_range = Some((first_index, second_index));
        tab.last_right_click = Some(first_index);

        let mut replacement = scan_path(&temp.path().to_owned(), IconSizes::default());
        replacement.reverse();
        tab.set_items(replacement);
        assert_eq!(tab.select_focus, Some(second_index));
        assert_eq!(tab.select_range, Some((second_index, first_index)));
        assert_eq!(tab.last_right_click, Some(second_index));
        let items = tab.items_opt.as_ref().unwrap();
        assert_eq!(items[second_index].path_opt(), Some(&first));
        assert!(items[second_index].state.selected);
        assert_eq!(items[first_index].path_opt(), Some(&second));
        assert!(items[first_index].state.highlighted);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn browse_selection_requires_reselecting_a_replaced_entry() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().to_path_buf();
        let file = root.join("chosen.txt");
        fs::write(&file, b"original")?;
        let mut tab = Tab::new(
            Location::Path(root.clone()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.set_items(scan_path(&root, IconSizes::default()));
        tab.select_paths(vec![file.clone()]);

        let modifiers = Modifiers::empty();
        let refresh = |tab: &mut Tab| -> io::Result<()> {
            let id = tab.storage_metadata.start().id();
            tab.update(
                Message::StorageMetadata(id, vec![(file.clone(), file.metadata()?)]),
                modifiers,
            );
            Ok(())
        };
        fs::write(&file, b"edited in place")?;
        refresh(&mut tab)?;
        assert_eq!(tab.selected_locations(), [Location::Path(file.clone())]);

        fs::rename(&file, root.join("first-original"))?;
        fs::write(&file, b"first new identity")?;
        refresh(&mut tab)?;
        assert!(tab.selected_locations().is_empty());
        assert_eq!(
            tab.gallery_item().and_then(|item| item.path_opt()),
            Some(&file)
        );

        tab.select_paths(vec![file.clone()]);
        fs::rename(&file, root.join("second-original"))?;
        fs::write(&file, b"second new identity")?;
        tab.set_items(scan_path(&root, IconSizes::default()));
        assert!(tab.selected_locations().is_empty());
        assert_eq!(
            tab.gallery_item().and_then(|item| item.path_opt()),
            Some(&file)
        );
        tab.select_paths(vec![file.clone()]);
        assert_eq!(tab.selected_locations(), [Location::Path(file)]);
        Ok(())
    }

    #[test]
    fn tab_click_single_selects_item() -> io::Result<()> {
        // Select the second directory with no keys held down
        tab_selects_item(&[1], Modifiers::empty(), &[false, true])
    }

    #[tokio::test]
    async fn tab_click_double_opens_folder() -> io::Result<()> {
        let (fs, mut tab) = tab_click_new(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        // Simulate double clicking second directory
        debug!("Emitting double click Message::DoubleClick(Some(1))");
        navigation_commands(&mut tab, Message::DoubleClick(Some(1))).await;

        // Path to second directory
        let second_dir = read_dir_sorted(path)?
            .into_iter()
            .filter(|p| p.is_dir())
            .nth(1)
            .expect("should be at least two directories");

        // Location should have changed to second_dir
        assert_eq_tab_path(&tab, &second_dir);

        Ok(())
    }

    #[test]
    fn tab_click_ctrl_selects_multiple() -> io::Result<()> {
        // Select the first and second directory by holding down ctrl
        tab_selects_item(&[0, 1], Modifiers::CTRL, &[true, true])
    }

    #[tokio::test]
    async fn tab_gonext_moves_forward_in_history() -> io::Result<()> {
        let (fs, mut tab, dirs) = tab_history().await?;
        let path = fs.path();

        // Rewind to the start
        for _ in 0..dirs.len() {
            debug!("Emitting Message::GoPrevious to rewind to the start",);
            navigation_commands(&mut tab, Message::GoPrevious).await;
        }
        assert_eq_tab_path(&tab, path);

        // Back to the future. Directories should be in the order they were opened.
        for dir in dirs {
            debug!("Emitting Message::GoNext",);
            navigation_commands(&mut tab, Message::GoNext).await;
            assert_eq_tab_path(&tab, &dir);
        }

        Ok(())
    }

    #[tokio::test]
    async fn tab_goprev_moves_backward_in_history() -> io::Result<()> {
        let (fs, mut tab, dirs) = tab_history().await?;
        let path = fs.path();

        for dir in dirs.into_iter().rev() {
            assert_eq_tab_path(&tab, &dir);
            debug!("Emitting Message::GoPrevious",);
            navigation_commands(&mut tab, Message::GoPrevious).await;
        }
        assert_eq_tab_path(&tab, path);

        Ok(())
    }

    #[test]
    fn tab_scroll_up_with_ctrl_modifier_zooms() -> io::Result<()> {
        let message_maybe =
            respond_to_scroll_direction(ScrollDelta::Pixels { x: 0.0, y: 1.0 }, &Modifiers::CTRL);
        assert!(message_maybe.is_some());
        assert!(matches!(message_maybe.unwrap(), Message::ZoomIn));
        Ok(())
    }

    #[test]
    fn tab_scroll_up_without_ctrl_modifier_does_not_zoom() -> io::Result<()> {
        let message_maybe = respond_to_scroll_direction(
            ScrollDelta::Pixels { x: 0.0, y: 1.0 },
            &Modifiers::empty(),
        );
        assert!(message_maybe.is_none());
        Ok(())
    }

    #[test]
    fn tab_scroll_down_with_ctrl_modifier_zooms() -> io::Result<()> {
        let message_maybe =
            respond_to_scroll_direction(ScrollDelta::Pixels { x: 0.0, y: -1.0 }, &Modifiers::CTRL);
        assert!(message_maybe.is_some());
        assert!(matches!(message_maybe.unwrap(), Message::ZoomOut));
        Ok(())
    }

    #[test]
    fn tab_scroll_down_without_ctrl_modifier_does_not_zoom() -> io::Result<()> {
        let message_maybe = respond_to_scroll_direction(
            ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            &Modifiers::empty(),
        );
        assert!(message_maybe.is_none());
        Ok(())
    }
    #[test]
    fn tab_empty_history_does_nothing_on_prev_next() -> io::Result<()> {
        let fs = simple_fs(0, NUM_NESTED, NUM_DIRS, 0, NAME_LEN)?;
        let path = fs.path();
        let mut tab = Tab::new(
            Location::Path(path.into()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );

        // Tab's location shouldn't change if GoPrev or GoNext is triggered
        debug!("Emitting Message::GoPrevious",);
        tab.update(Message::GoPrevious, Modifiers::empty());
        assert_eq_tab_path(&tab, path);

        debug!("Emitting Message::GoNext",);
        tab.update(Message::GoNext, Modifiers::empty());
        assert_eq_tab_path(&tab, path);

        Ok(())
    }

    #[tokio::test]
    async fn tab_locationup_moves_up_hierarchy() -> io::Result<()> {
        let fs = simple_fs(0, NUM_NESTED, NUM_DIRS, 0, NAME_LEN)?;
        let path = fs.path();
        let mut next_dir = filter_dirs(path)?
            .next()
            .expect("should be at least one directory");

        let mut tab = Tab::new(
            Location::Path(next_dir.clone()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        // This will eventually yield false once root is hit
        while next_dir.pop() {
            debug!("Emitting Message::LocationUp",);
            navigation_commands(&mut tab, Message::LocationUp).await;
            assert_eq_tab_path(&tab, &next_dir);
        }

        Ok(())
    }

    #[test]
    fn sort_long_number_file_names() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        // Create files with names 255 characters long that only contain a single number
        // Example: 0000...0 for 255 characters
        // https://en.wikipedia.org/wiki/Filename#Comparison_of_filename_limitations
        let mut base_nums: Vec<_> = ('0'..='9').collect();
        fastrand::shuffle(&mut base_nums);
        debug!("Shuffled numbers for paths: {base_nums:?}");
        let paths: Vec<_> = base_nums
            .iter()
            .copied()
            .map(|base| path.join(std::iter::repeat_n(base, 255).collect::<String>()))
            .collect();

        for (file, base) in paths.iter().zip(base_nums) {
            trace!("Creating long file name for {base}");
            fs::File::create(file)?;
        }

        debug!("Creating tab for directory of long file names");
        Tab::new(
            Location::Path(path.into()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );

        Ok(())
    }

    #[test]
    fn mode_calculations() {
        use super::{
            MODE_SHIFT_GROUP, MODE_SHIFT_OTHER, MODE_SHIFT_USER, get_mode_part, set_mode_part,
        };
        for user in 0..=7 {
            for group in 0..=7 {
                for other in 0..=7 {
                    let mode = (user << MODE_SHIFT_USER)
                        | (group << MODE_SHIFT_GROUP)
                        | (other << MODE_SHIFT_OTHER);
                    assert_eq!(format!("{mode:03o}"), format!("{user:o}{group:o}{other:o}"),);
                    assert_eq!(get_mode_part(mode, MODE_SHIFT_USER), user);
                    assert_eq!(get_mode_part(mode, MODE_SHIFT_GROUP), group);
                    assert_eq!(get_mode_part(mode, MODE_SHIFT_OTHER), other);

                    let mode_no_user = (group << MODE_SHIFT_GROUP) | (other << MODE_SHIFT_OTHER);
                    assert_eq!(
                        format!("{mode_no_user:03o}"),
                        format!("0{group:o}{other:o}")
                    );
                    assert_eq!(set_mode_part(mode_no_user, MODE_SHIFT_USER, user), mode);

                    let mode_no_group = (user << MODE_SHIFT_USER) | (other << MODE_SHIFT_OTHER);
                    assert_eq!(
                        format!("{mode_no_group:03o}"),
                        format!("{user:o}0{other:o}")
                    );
                    assert_eq!(set_mode_part(mode_no_group, MODE_SHIFT_GROUP, group), mode);

                    let mode_no_other = (user << MODE_SHIFT_USER) | (group << MODE_SHIFT_GROUP);
                    assert_eq!(
                        format!("{mode_no_other:03o}"),
                        format!("{user:o}{group:o}0")
                    );
                    assert_eq!(set_mode_part(mode_no_other, MODE_SHIFT_OTHER, other), mode);
                }
            }
        }
    }

    #[test]
    fn directory_child_count_keeps_error_and_limit_distinct_from_empty() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        assert_eq!(
            super::count_directory_children(directory.path(), 1)?,
            Some(0)
        );
        fs::write(directory.path().join("first"), [])?;
        fs::write(directory.path().join("second"), [])?;
        assert_eq!(
            super::count_directory_children(directory.path(), 2)?,
            Some(2)
        );
        assert_eq!(super::count_directory_children(directory.path(), 1)?, None);
        assert_eq!(
            super::count_directory_children(&directory.path().join("missing"), 2)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        Ok(())
    }

    #[test]
    fn item_thumbnail_text_preview_small_utf8_returns_text() -> io::Result<()> {
        let dir = TempDir::new()?;
        let path = dir.path().join("preview.txt");
        fs::write(&path, "Hello, world!")?;
        let metadata = fs::metadata(&path)?;
        let item_metadata = ItemMetadata::Path {
            metadata,
            link_metadata: None,
            children_opt: None,
        };
        let thumb = ItemThumbnail::new(
            &path,
            item_metadata,
            mime::TEXT_PLAIN,
            128,
            100 * 1024 * 1024,
            1,
            8,
        );
        assert!(
            matches!(thumb, ItemThumbnail::Text(_)),
            "small text file should produce Text thumbnail"
        );
        Ok(())
    }

    #[test]
    fn item_thumbnail_text_preview_empty_file_returns_not_image() -> io::Result<()> {
        let dir = TempDir::new()?;
        let path = dir.path().join("empty.txt");
        fs::File::create(&path)?;
        let metadata = fs::metadata(&path)?;
        let item_metadata = ItemMetadata::Path {
            metadata,
            link_metadata: None,
            children_opt: None,
        };
        let thumb = ItemThumbnail::new(
            &path,
            item_metadata,
            mime::TEXT_PLAIN,
            128,
            100 * 1024 * 1024,
            1,
            8,
        );
        assert!(
            matches!(thumb, ItemThumbnail::NotImage),
            "empty text file should produce NotImage (no read)"
        );
        Ok(())
    }

    #[test]
    fn item_thumbnail_text_preview_invalid_utf8_uses_valid_prefix() -> io::Result<()> {
        let dir = TempDir::new()?;
        let path = dir.path().join("invalid_utf8.txt");
        // Valid UTF-8 "ab" then invalid byte sequence then "c"
        fs::write(&path, b"ab\xff\xfe\xfdc")?;
        let metadata = fs::metadata(&path)?;
        let item_metadata = ItemMetadata::Path {
            metadata,
            link_metadata: None,
            children_opt: None,
        };
        let thumb = ItemThumbnail::new(
            &path,
            item_metadata,
            mime::TEXT_PLAIN,
            128,
            100 * 1024 * 1024,
            1,
            8,
        );
        match &thumb {
            ItemThumbnail::Text(content) => {
                // Text editor content may add a trailing newline
                assert_eq!(content.text().trim_end(), "ab");
            }
            _ => panic!(
                "expected Text thumbnail with valid prefix only, got {:?}",
                thumb
            ),
        }
        Ok(())
    }
}
