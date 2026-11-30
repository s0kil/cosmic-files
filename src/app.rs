// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use crate::scan::has_recents;
use crate::trash::TrashItem;
use cosmic::app::{self, Core, Task, context_drawer};
use cosmic::core::Auto;
use cosmic::cosmic_config::{self, ConfigGet, ConfigSet};
use cosmic::iced::clipboard::dnd::DndAction;
use cosmic::iced::core::widget::operation::focusable::unfocus;
use cosmic::iced::core::{SmolStr, text};
use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::keyboard::key::{Named, Physical};
use cosmic::iced::keyboard::{Event as KeyEvent, Key, Modifiers};
#[cfg(all(feature = "wayland", feature = "desktop-applet"))]
use cosmic::iced::platform_specific::shell::wayland::commands::overlap_notify::overlap_notify;
use cosmic::iced::runtime::{clipboard, task};
use cosmic::iced::widget::button::focus;
use cosmic::iced::widget::scrollable;
use cosmic::iced::widget::scrollable::AbsoluteOffset;
use cosmic::iced::window::{self, Event as WindowEvent, Id as WindowId};
use cosmic::iced::{self, Alignment, Event, Length, Size, Subscription, event, mouse, stream};
#[cfg(all(feature = "wayland", feature = "desktop-applet"))]
use cosmic::iced::{
    Limits, Point, Rectangle,
    event::wayland::{Event as WaylandEvent, OutputEvent, OverlapNotifyEvent},
    platform_specific::runtime::wayland::layer_surface::{
        IcedMargin, IcedOutput, SctkLayerSurfaceSettings,
    },
    platform_specific::shell::wayland::commands::layer_surface::{
        Anchor, KeyboardInteractivity, Layer, destroy_layer_surface,
    },
};
use cosmic::widget::about::About;
use cosmic::widget::dnd_destination::DragId;
use cosmic::widget::menu::action::MenuAction;
use cosmic::widget::menu::key_bind::KeyBind;
use cosmic::widget::segmented_button::{self, Entity, ReorderEvent};
use cosmic::widget::{self, icon, settings, space};
use cosmic::{Application, ApplicationExt, Element, cosmic_theme, executor, surface, theme};
use mime_guess::Mime;
use notify_debouncer_full::notify::{self, RecommendedWatcher};
use notify_debouncer_full::{DebouncedEvent, Debouncer, RecommendedCache, new_debouncer};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::Key as SlotMapKey;
use std::any::TypeId;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::{self, Duration, Instant};
use std::{env, fmt, fs, io, process};
use tokio::sync::mpsc;
#[cfg(all(feature = "wayland", feature = "desktop-applet"))]
use wayland_client::{Proxy, protocol::wl_output::WlOutput};

use crate::clipboard::{
    ClipboardCache, ClipboardCopy, ClipboardKind, ClipboardPaste, ClipboardPasteImage,
    ClipboardPasteText, ClipboardPasteVideo,
};
use crate::config::{
    AppTheme, Config, DesktopConfig, Favorite, IconSizes, ListDensity, State, TIME_CONFIG_ID,
    TabConfig, TimeConfig, TypeToSearch,
};
use crate::dialog::{Dialog, DialogKind, DialogMessage, DialogResult, DialogSettings};
use crate::item::{FsKind, Item, ItemMetadata, folder_icon_symbolic, item_from_path};
use crate::key_bind::key_binds;
use crate::localize::LANGUAGE_SORTER;
use crate::location::{Location, ScannedLocation, SearchLocation};
use crate::mime_app::{self, MimeApp, MimeAppCache, MimeAppMatch};
use crate::mounter::{
    MOUNTERS, MounterAuth, MounterItem, MounterItems, MounterKey, MounterMessage,
};
use crate::operation::{
    Controller, Operation, OperationError, OperationErrorType, OperationSelection, ReplaceResult,
    SourceGuard, copy_unique_path,
};
use crate::saved_search::{
    FilePinIdentity, SavedSearch, SavedSearchEntry, SavedSearchId, SavedSearchRoot,
    SavedSearchStore, SearchPreferences,
};
use crate::spawn_detached::spawn_detached;
use crate::storage::{
    DirectoryIdentity, SidebarStorage, StorageRequests, reconcile_watcher, watcher_metadata_paths,
};
use crate::tab::{self, HOVER_DURATION, HeadingOptions, SORT_OPTION_FALLBACK, ScrollAnchor, Tab};
use crate::trash::{Trash, TrashExt};
use crate::workspace::{MAX_WORKSPACE_TABS, WorkspaceLocator, WorkspaceSnapshot, WorkspaceTab};
use crate::zoom::{zoom_in_view, zoom_out_view, zoom_to_default};
use crate::{FxOrderMap, context_action, fl, home_dir, menu, mime_icon};

static PANE_TRANSFER_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("pane-transfer-confirm"));
static PERMANENT_DELETE_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("permanent-delete-button"));

static DELETE_TRASH_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("delete-trash-button"));

static CONFIRM_OPEN_WITH_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("confirm-open-with-button"));

static CONFIRM_CONTEXT_ACTION_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("confirm-context-action-button"));

static EMPTY_TRASH_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("empty-trash-button"));

static SET_EXECUTABLE_AND_LAUNCH_CONFIRM_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("set-executable-and-launch-confirm-button"));

static FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("favorite-path-error-remove-button"));

static MOUNT_ERROR_TRY_AGAIN_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("mount-error-try-again-button"));

#[derive(Clone, Debug)]
pub enum Mode {
    App,
    Desktop,
}

#[derive(Clone, Debug)]
pub struct Flags {
    pub config_handler: Option<cosmic_config::Config>,
    pub config: Config,
    pub state_handler: Option<cosmic_config::Config>,
    pub state: State,
    pub mode: Mode,
    pub locations: Vec<Location>,
    pub uris: Vec<url::Url>,
    pub explicit_launch: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    About,
    AddToSidebar,
    Compress,
    Copy,
    CopyPath,
    CopyTo,
    Cut,
    CosmicSettingsDesktop,
    CosmicSettingsDisplays,
    CosmicSettingsWallpaper,
    DesktopViewOptions,
    Delete,
    EditHistory,
    EditLocation,
    Eject,
    EmptyTrash,
    #[cfg(feature = "desktop")]
    ExecEntryAction(usize),
    ExtractHere,
    ExtractTo,
    FolderFilter,
    Gallery,
    HistoryNext,
    HistoryPrevious,
    ItemDown,
    ItemLeft,
    ItemPageDown,
    ItemPageUp,
    ItemRight,
    ItemUp,
    LocationUp,
    MoveTo,
    NewFile,
    NewFolder,
    Open,
    OpenInNewTab,
    OpenInNewWindow,
    OpenItemLocation,
    OpenTerminal,
    OpenWith,
    RunContextAction(usize),
    Paste,
    PermanentlyDelete,
    PinContainingFolder,
    Preview,
    Reload,
    RemoveFromRecents,
    Rename,
    RestoreFromTrash,
    SearchActivate,
    SelectFirst,
    SelectLast,
    SelectAll,
    SetSort(HeadingOptions, bool),
    Settings,
    TabClose,
    TabNew,
    TabNext,
    TabPrev,
    TabReopen,
    RestoreWorkspace,
    ClearWorkspace,
    SplitToggle,
    FocusOtherPane,
    SwapPanes,
    TabViewGrid,
    TabViewList,
    ToggleFoldersFirst,
    ToggleShowHidden,
    ToggleSort(HeadingOptions),
    WindowClose,
    WindowNew,
    ZoomDefault,
    ZoomIn,
    ZoomOut,
    Recents,
}

impl Action {
    const fn message(&self, entity_opt: Option<Entity>) -> Message {
        match self {
            Self::About => Message::ToggleContextPage(ContextPage::About),
            Self::AddToSidebar => Message::AddToSidebar(entity_opt),
            Self::Compress => Message::Compress(entity_opt),
            Self::Copy => Message::Copy(entity_opt),
            Self::CopyPath => Message::CopyPath(entity_opt),
            Self::CopyTo => Message::CopyTo(entity_opt),
            Self::Cut => Message::Cut(entity_opt),
            Self::CosmicSettingsDesktop => Message::CosmicSettings("desktop"),
            Self::CosmicSettingsDisplays => Message::CosmicSettings("displays"),
            Self::CosmicSettingsWallpaper => Message::CosmicSettings("wallpaper"),
            Self::Delete => Message::Delete(entity_opt),
            Self::DesktopViewOptions => Message::DesktopViewOptions,
            Self::EditHistory => Message::ToggleContextPage(ContextPage::EditHistory),
            Self::EditLocation => Message::TabMessage(entity_opt, tab::Message::EditLocationEnable),
            Self::Eject => Message::Eject,
            Self::EmptyTrash => Message::TabMessage(None, tab::Message::EmptyTrash),
            Self::ExtractHere => Message::ExtractHere(entity_opt),
            Self::ExtractTo => Message::ExtractTo(entity_opt),
            #[cfg(feature = "desktop")]
            Self::ExecEntryAction(action) => {
                Message::TabMessage(entity_opt, tab::Message::ExecEntryAction(None, *action))
            }
            Self::FolderFilter => {
                Message::TabMessage(entity_opt, tab::Message::FolderFilterActivate)
            }
            Self::Gallery => Message::TabMessage(entity_opt, tab::Message::GalleryToggle),
            Self::HistoryNext => Message::TabMessage(entity_opt, tab::Message::GoNext),
            Self::HistoryPrevious => Message::TabMessage(entity_opt, tab::Message::GoPrevious),
            Self::ItemDown => Message::TabMessage(entity_opt, tab::Message::ItemDown),
            Self::ItemLeft => Message::TabMessage(entity_opt, tab::Message::ItemLeft),
            Self::ItemPageDown => Message::TabMessage(entity_opt, tab::Message::ItemPageDown),
            Self::ItemPageUp => Message::TabMessage(entity_opt, tab::Message::ItemPageUp),
            Self::ItemRight => Message::TabMessage(entity_opt, tab::Message::ItemRight),
            Self::ItemUp => Message::TabMessage(entity_opt, tab::Message::ItemUp),
            Self::LocationUp => Message::TabMessage(entity_opt, tab::Message::LocationUp),
            Self::MoveTo => Message::MoveTo(entity_opt),
            Self::NewFile => Message::NewItem(entity_opt, false),
            Self::NewFolder => Message::NewItem(entity_opt, true),
            Self::Open => Message::TabMessage(entity_opt, tab::Message::Open(None)),
            Self::OpenInNewTab => Message::OpenInNewTab(entity_opt),
            Self::OpenInNewWindow => Message::OpenInNewWindow(entity_opt),
            Self::OpenItemLocation => Message::OpenItemLocation(entity_opt),
            Self::OpenTerminal => Message::OpenTerminal(entity_opt),
            Self::OpenWith => Message::OpenWithDialog(entity_opt),
            Self::RunContextAction(action) => {
                Message::TabMessage(entity_opt, tab::Message::RunContextAction(*action))
            }
            Self::Paste => Message::Paste(entity_opt),
            Self::PermanentlyDelete => Message::PermanentlyDelete(entity_opt),
            Self::PinContainingFolder => Message::PinContainingFolder(entity_opt),
            Self::Preview => Message::Preview(entity_opt),
            Self::Reload => Message::TabMessage(entity_opt, tab::Message::Reload),
            Self::RemoveFromRecents => Message::RemoveFromRecents(entity_opt),
            Self::Rename => Message::Rename(entity_opt),
            Self::RestoreFromTrash => Message::RestoreFromTrash(entity_opt),
            Self::SearchActivate => Message::SearchActivate,
            Self::SelectAll => Message::TabMessage(entity_opt, tab::Message::SelectAll),
            Self::SelectFirst => Message::TabMessage(entity_opt, tab::Message::SelectFirst),
            Self::SelectLast => Message::TabMessage(entity_opt, tab::Message::SelectLast),
            Self::SetSort(sort, dir) => {
                Message::TabMessage(entity_opt, tab::Message::SetSort(*sort, *dir))
            }
            Self::Settings => Message::ToggleContextPage(ContextPage::Settings),
            Self::TabClose => Message::TabClose(entity_opt),
            Self::TabNew => Message::TabNew,
            Self::TabNext => Message::TabNext,
            Self::TabPrev => Message::TabPrev,
            Self::TabReopen => Message::TabReopen,
            Self::RestoreWorkspace => Message::RestoreWorkspace,
            Self::ClearWorkspace => Message::ClearWorkspace,
            Self::SplitToggle => Message::SplitToggle,
            Self::FocusOtherPane => Message::FocusOtherPane,
            Self::SwapPanes => Message::SwapPanes,
            Self::TabViewGrid => Message::TabView(entity_opt, tab::View::Grid),
            Self::TabViewList => Message::TabView(entity_opt, tab::View::List),
            Self::ToggleFoldersFirst => Message::ToggleFoldersFirst,
            Self::ToggleShowHidden => Message::ToggleShowHidden,
            Self::ToggleSort(sort) => {
                Message::TabMessage(entity_opt, tab::Message::ToggleSort(*sort))
            }
            Self::WindowClose => Message::WindowClose,
            Self::WindowNew => Message::WindowNew,
            Self::ZoomDefault => Message::ZoomDefault(entity_opt),
            Self::ZoomIn => Message::ZoomIn(entity_opt),
            Self::ZoomOut => Message::ZoomOut(entity_opt),
            Self::Recents => Message::Recents,
        }
    }
}

#[cfg(test)]
mod action_tests {
    use super::{Action, ContextPage, Message, NavMenuAction, SavedSearch, Tab, tab};
    use cosmic::widget::menu::action::MenuAction;
    use cosmic::widget::segmented_button;

    // The exhaustive match requires each new action to have a test case.
    // Construct the expected message separately and check its payload as well.
    macro_rules! check_routes {
        ($target:ident; $($(#[$meta:meta])* $action:ident $(($($argument:expr),+))? => $message:expr),+ $(,)?) => {
            fn covered(action: Action) {
                match action {
                    $($(#[$meta])* Action::$action $(($(check_routes!(@ignore $argument)),+))? => {}),+
                }
            }
            paste::paste! {
                $(
                    $(#[$meta])*
                    #[test]
                    fn [<route_ $action:snake>]() {
                        check_route(Action::$action $(($($argument),+))?, |$target| {
                            let _ = $target;
                            $message
                        });
                    }
                )+
            }
        };
        (@ignore $argument:expr) => { _ };
    }

    // Context-menu clicks start in the tab. Keyboard and header actions use
    // the same Action type directly from the window.
    fn check_route(action: Action, expected: impl Fn(Option<segmented_button::Entity>) -> Message) {
        covered(action);
        let mut tabs = segmented_button::Model::<segmented_button::SingleSelect>::default();
        let entity = tabs.insert().id();
        let mut tab = Tab::new(
            crate::location::Location::Recents,
            Default::default(),
            Default::default(),
            None,
            cosmic::widget::Id::unique(),
            None,
        );
        let commands = tab.update(tab::Message::ContextAction(action), Default::default());
        let mut dispatched = commands.iter().filter_map(|command| match command {
            tab::Command::Action(action) => Some(*action),
            _ => None,
        });
        assert_eq!(dispatched.next(), Some(action), "context menu dispatch");
        assert_eq!(dispatched.next(), None, "duplicated context menu dispatch");
        for target in [None, Some(entity)] {
            let actual = action.message(target);
            let expected = expected(target);
            assert_eq!(format!("{actual:?}"), format!("{expected:?}"), "{action:?}");
        }
        let header_message = MenuAction::message(&action);
        assert_eq!(
            format!("{header_message:?}"),
            format!("{:?}", expected(None))
        );
    }

    #[test]
    fn sidebar_routes_preserve_the_command_and_its_target() -> std::io::Result<()> {
        let mut sidebar = segmented_button::Model::<segmented_button::SingleSelect>::default();
        let entity = sidebar.insert().id();
        let fixture = tempfile::tempdir()?;
        let search = SavedSearch::capture(
            "Budget".into(),
            fixture.path(),
            "budget".into(),
            false,
            Default::default(),
        )?
        .id;
        use NavMenuAction::*;
        for action in [
            ClearRecents,
            EmptyTrash,
            Open(entity),
            OpenWith(entity),
            OpenInNewTab(entity),
            OpenInNewWindow(entity),
            Preview(entity),
            RunContextAction(entity, 5),
            RemoveFromSidebar(entity),
            ChangeSidebarLabel(entity),
            ReselectFilePin(entity),
            OpenSavedSearch(search),
            EditSavedSearch(search),
            RemoveSavedSearch(search),
        ] {
            let cosmic::Action::App(Message::NavMenuAction(dispatched)) = action.message() else {
                panic!("unexpected routing for {action:?}");
            };
            assert_eq!(dispatched, action);
        }
        Ok(())
    }

    use tab::HeadingOptions::{Modified, Size};

    check_routes! { target;
                About => Message::ToggleContextPage(ContextPage::About),
                AddToSidebar => Message::AddToSidebar(target),
                Compress => Message::Compress(target),
                Copy => Message::Copy(target),
                CopyPath => Message::CopyPath(target),
                CopyTo => Message::CopyTo(target),
                Cut => Message::Cut(target),
                CosmicSettingsDesktop => Message::CosmicSettings("desktop"),
                CosmicSettingsDisplays => Message::CosmicSettings("displays"),
                CosmicSettingsWallpaper => Message::CosmicSettings("wallpaper"),
                DesktopViewOptions => Message::DesktopViewOptions,
                Delete => Message::Delete(target),
                EditHistory => Message::ToggleContextPage(ContextPage::EditHistory),
                EditLocation => Message::TabMessage(target, tab::Message::EditLocationEnable),
                Eject => Message::Eject,
                EmptyTrash => Message::TabMessage(None, tab::Message::EmptyTrash),
                #[cfg(feature = "desktop")]
                ExecEntryAction(7) =>
                    Message::TabMessage(target, tab::Message::ExecEntryAction(None, 7)),
                ExtractHere => Message::ExtractHere(target),
                ExtractTo => Message::ExtractTo(target),
                FolderFilter => Message::TabMessage(target, tab::Message::FolderFilterActivate),
                Gallery => Message::TabMessage(target, tab::Message::GalleryToggle),
                HistoryNext => Message::TabMessage(target, tab::Message::GoNext),
                HistoryPrevious => Message::TabMessage(target, tab::Message::GoPrevious),
                ItemDown => Message::TabMessage(target, tab::Message::ItemDown),
                ItemLeft => Message::TabMessage(target, tab::Message::ItemLeft),
                ItemPageDown => Message::TabMessage(target, tab::Message::ItemPageDown),
                ItemPageUp => Message::TabMessage(target, tab::Message::ItemPageUp),
                ItemRight => Message::TabMessage(target, tab::Message::ItemRight),
                ItemUp => Message::TabMessage(target, tab::Message::ItemUp),
                LocationUp => Message::TabMessage(target, tab::Message::LocationUp),
                MoveTo => Message::MoveTo(target),
                NewFile => Message::NewItem(target, false),
                NewFolder => Message::NewItem(target, true),
                Open => Message::TabMessage(target, tab::Message::Open(None)),
                OpenInNewTab => Message::OpenInNewTab(target),
                OpenInNewWindow => Message::OpenInNewWindow(target),
                OpenItemLocation => Message::OpenItemLocation(target),
                OpenTerminal => Message::OpenTerminal(target),
                OpenWith => Message::OpenWithDialog(target),
                RunContextAction(11) => Message::TabMessage(target, tab::Message::RunContextAction(11)),
                Paste => Message::Paste(target),
                PermanentlyDelete => Message::PermanentlyDelete(target),
                PinContainingFolder => Message::PinContainingFolder(target),
                Preview => Message::Preview(target),
                Reload => Message::TabMessage(target, tab::Message::Reload),
                RemoveFromRecents => Message::RemoveFromRecents(target),
                Rename => Message::Rename(target),
                RestoreFromTrash => Message::RestoreFromTrash(target),
                SearchActivate => Message::SearchActivate,
                SelectFirst => Message::TabMessage(target, tab::Message::SelectFirst),
                SelectLast => Message::TabMessage(target, tab::Message::SelectLast),
                SelectAll => Message::TabMessage(target, tab::Message::SelectAll),
                SetSort(Modified, false) =>
                    Message::TabMessage(target, tab::Message::SetSort(Modified, false)),
                Settings => Message::ToggleContextPage(ContextPage::Settings),
                TabClose => Message::TabClose(target),
                TabNew => Message::TabNew,
                TabNext => Message::TabNext,
                TabPrev => Message::TabPrev,
                TabReopen => Message::TabReopen,
                RestoreWorkspace => Message::RestoreWorkspace,
                ClearWorkspace => Message::ClearWorkspace,
                SplitToggle => Message::SplitToggle,
                FocusOtherPane => Message::FocusOtherPane,
                SwapPanes => Message::SwapPanes,
                TabViewGrid => Message::TabView(target, tab::View::Grid),
                TabViewList => Message::TabView(target, tab::View::List),
                ToggleFoldersFirst => Message::ToggleFoldersFirst,
                ToggleShowHidden => Message::ToggleShowHidden,
                ToggleSort(Size) => Message::TabMessage(target, tab::Message::ToggleSort(Size)),
                WindowClose => Message::WindowClose,
                WindowNew => Message::WindowNew,
                ZoomDefault => Message::ZoomDefault(target),
                ZoomIn => Message::ZoomIn(target),
                ZoomOut => Message::ZoomOut(target),
                Recents => Message::Recents,
    }
}

impl MenuAction for Action {
    type Message = Message;

    fn message(&self) -> Message {
        self.message(None)
    }
}

#[derive(Clone, Debug)]
pub struct PreviewItem(pub Box<Item>);

impl PartialEq for PreviewItem {
    fn eq(&self, other: &Self) -> bool {
        self.0.location_opt == other.0.location_opt
    }
}

impl Eq for PreviewItem {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewKind {
    Custom(PreviewItem),
    Location(Location),
    Selected,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NavMenuAction {
    ClearRecents,
    EmptyTrash,
    Open(segmented_button::Entity),
    OpenWith(segmented_button::Entity),
    OpenInNewTab(segmented_button::Entity),
    OpenInNewWindow(segmented_button::Entity),
    Preview(segmented_button::Entity),
    RunContextAction(segmented_button::Entity, usize),
    RemoveFromSidebar(segmented_button::Entity),
    ChangeSidebarLabel(segmented_button::Entity),
    ReselectFilePin(segmented_button::Entity),
    OpenSavedSearch(SavedSearchId),
    EditSavedSearch(SavedSearchId),
    RemoveSavedSearch(SavedSearchId),
}

impl MenuAction for NavMenuAction {
    type Message = cosmic::Action<Message>;

    fn message(&self) -> Self::Message {
        cosmic::Action::App(Message::NavMenuAction(*self))
    }
}

/// Messages that are used specifically by our [`App`].
#[derive(Clone, Debug)]
pub enum Message {
    AddToSidebar(Option<Entity>),
    PinContainingFolder(Option<Entity>),
    SaveSearch(Entity),
    SavedSearchList(Vec<SavedSearchEntry>),
    SavedSearchSaved(Result<Vec<SavedSearchEntry>, String>),
    FilePinOpened(Favorite, Result<(), io::ErrorKind>),
    FilePinReselected(u64, Favorite, DialogResult),
    FilePinRebound(
        Favorite,
        PathBuf,
        Result<Option<FilePinIdentity>, io::ErrorKind>,
    ),
    FilePinsMoved(Vec<(Favorite, PathBuf)>),
    RemoveFilePin(Favorite),
    SavedSearchOpened(SavedSearch, Result<Location, String>),
    RestoreWorkspace,
    ClearWorkspace,
    SetRestoreWorkspace(bool),
    WorkspaceRestored(Option<WorkspaceSnapshot>),
    WorkspaceCleared(Result<(), String>),
    WorkspaceTabResolved(Entity, u64, Result<ResolvedWorkspaceTab, io::ErrorKind>),
    WorkspaceCloseReady(WindowId, Result<(), String>),
    SplitToggle,
    FocusOtherPane,
    SwapPanes,
    PanePointerActivate(Entity),
    TransferToOtherPane {
        source: Entity,
        destination: Entity,
        move_files: bool,
    },
    AppTheme(AppTheme),
    CloseToast(widget::ToastId),
    Compress(Option<Entity>),
    Config(Config),
    Copy(Option<Entity>),
    CopyPath(Option<Entity>),
    CopyTo(Option<Entity>),
    CopyToResult(u64, DialogResult),
    CosmicSettings(&'static str),
    Cut(Option<Entity>),
    Delete(Option<Entity>),
    DesktopConfig(DesktopConfig),
    DesktopViewOptions,
    DesktopDialogs(bool),
    DialogCancel,
    DialogComplete,
    Eject,
    FileDialogMessage(DialogMessage),
    DialogPush(DialogPage, Option<widget::Id>),
    DialogUpdate(DialogPage),
    DialogUpdateComplete(DialogPage),
    ExtractHere(Option<Entity>),
    ExtractTo(Option<Entity>),
    ExtractToResult(u64, DialogResult),
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    Focused(window::Id),
    Key(window::Id, Modifiers, Key, Physical, Option<SmolStr>),
    LaunchUrl(String),
    MaybeExit,
    ModifiersChanged(window::Id, Modifiers),
    MounterItems(MounterKey, MounterItems),
    MountResult(MounterKey, MounterItem, Result<bool, String>),
    Mouse(window::Id, mouse::Button),
    MoveTo(Option<Entity>),
    MoveToResult(u64, DialogResult),
    NavBarClose(Entity),
    NavBarContext(Entity),
    NavMenuAction(NavMenuAction),
    NetworkAuth(MounterKey, String, MounterAuth, mpsc::Sender<MounterAuth>),
    NetworkDriveInput(String),
    NetworkDriveOpenEntityAfterMount {
        entity: Entity,
    },
    NetworkDriveOpenTabAfterMount {
        location: Location,
    },
    NetworkDriveSubmit,
    NetworkResult(MounterKey, String, Result<bool, String>),
    NewItem(Option<Entity>, bool),
    #[cfg(feature = "notify")]
    Notification(Arc<std::sync::Mutex<notify_rust::NotificationHandle>>),
    NotifyEvents(Vec<DebouncedEvent>),
    NotifyWatcher(WatcherWrapper),
    WatcherUpdated(WatcherWrapper, FxHashSet<PathBuf>),
    FavoriteType(PathBuf, u64, bool),
    TrashIcon(u64, bool),
    OpenTerminal(Option<Entity>),
    OpenInNewTab(Option<Entity>),
    OpenInNewWindow(Option<Entity>),
    OpenSelectedDirectories(Entity, Location, Vec<PathBuf>, bool),
    OpenItemLocation(Option<Entity>),
    OpenContainingFolder(Entity),
    CloseCompactDetails,
    OpenWithBrowse,
    OpenWithDialog(Option<Entity>),
    OpenWithSelection(usize),
    OpenWithSearchClear,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    Overlap(window::Id, OverlapNotifyEvent),
    Paste(Option<Entity>),
    PasteContents(PathBuf, ClipboardPaste),
    PasteImage(PathBuf),
    PasteImageContents(PathBuf, ClipboardPasteImage),
    PasteText(PathBuf),
    PasteTextContents(PathBuf, ClipboardPasteText),
    PasteVideo(PathBuf),
    PasteVideoContents(PathBuf, ClipboardPasteVideo),
    CheckClipboard,
    CheckClipboardImage,
    CheckClipboardVideo,
    CheckClipboardText,
    RetryCheckClipboard(ClipboardCache),
    ClipboardCached(ClipboardCache),
    PendingCancel(u64),
    PendingCancelAll,
    #[cfg(feature = "a11y")]
    AnnounceOperations,
    PendingComplete(u64, OperationSelection),
    PendingDismiss,
    PendingError(u64, OperationError),
    PendingResults(Vec<(u64, OperationSelection)>, Vec<(u64, OperationError)>),
    PendingPause(u64, bool),
    PendingPauseAll(bool),
    PermanentlyDelete(Option<Entity>),
    Preview(Option<Entity>),
    ReloadMimeAppCache,
    ReorderTab(ReorderEvent),
    RescanRecents,
    RescanTrash,
    RemoveFromRecents(Option<Entity>),
    Rename(Option<Entity>),
    ReplaceScope(widget::Id, bool),
    ReplaceResult(widget::Id, ReplaceResult),
    RestoreFromTrash(Option<Entity>),
    SaveSortNames,
    ScrollTab(i16),
    SearchActivate,
    SearchActivateWithFocus(Entity, Location, Option<widget::Id>),
    SearchClear,
    SearchInput(String),
    SearchSubmit,
    SearchInputFocus(bool),
    SearchPreedit(WindowId, bool),
    SetShowDetails(bool),
    SetShowRecents(bool),
    SetTypeToSearch(TypeToSearch),
    SystemThemeModeChange,
    Size(window::Id, Size),
    TabActivate(Entity),
    TabNext,
    TabPrev,
    TabClose(Option<Entity>),
    TabConfig(TabConfig),
    TabDiscard(Entity),
    TabMessage(Option<Entity>, tab::Message),
    TabNew,
    TabReopen,
    TabRescan(Entity, u64, Location, ScannedLocation, Option<Vec<PathBuf>>),
    TabView(Option<Entity>, tab::View),
    TimeConfigChange(TimeConfig),
    ToggleContextPage(ContextPage),
    ToggleFoldersFirst,
    ToggleShowHidden,
    Undo(usize),
    UndoTrash(widget::ToastId, Arc<[PathBuf]>),
    UndoTrashStart(Vec<TrashItem>),
    WindowClose,
    WindowCloseRequested(window::Id),
    WindowMaximize(window::Id, bool),
    WindowNew,
    ZoomDefault(Option<Entity>),
    ZoomIn(Option<Entity>),
    ZoomOut(Option<Entity>),
    DndHoverLocTimeout(Location),
    DndHoverTabTimeout(Entity),
    DndEnterNav(Entity),
    DndExitNav,
    DndEnterTab(Entity, Vec<String>),
    DndExitTab,
    DndDropTab(Entity, Option<ClipboardPaste>, DndAction),
    DndDropNav(Entity, Option<ClipboardPaste>, DndAction),
    Recents,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    OutputEvent(OutputEvent, WlOutput),
    Cosmic(app::Action),
    None,
    Surface(surface::Action<Message>),
    CutPaths(Vec<PathBuf>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextPage {
    About,
    EditHistory,
    NetworkDrive,
    Preview(Option<Entity>, PreviewKind),
    Settings,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ArchiveType {
    Tgz,
    #[default]
    Zip,
}

impl ArchiveType {
    pub const fn all() -> &'static [Self] {
        &[Self::Tgz, Self::Zip]
    }

    pub const fn extension(&self) -> &str {
        match self {
            Self::Tgz => ".tgz",
            Self::Zip => ".zip",
        }
    }
}

impl AsRef<str> for ArchiveType {
    fn as_ref(&self) -> &str {
        self.extension()
    }
}

#[derive(Clone, Debug)]
pub enum DialogPage {
    Compress {
        paths: Box<[PathBuf]>,
        to: PathBuf,
        name: String,
        archive_type: ArchiveType,
        password: Option<String>,
    },
    EmptyTrash,
    FailedOperation(u64),
    FailedOperations(Vec<u64>),
    ExtractPassword {
        id: u64,
        password: String,
    },
    MountError {
        mounter_key: MounterKey,
        item: MounterItem,
        error: String,
    },
    NetworkAuth {
        mounter_key: MounterKey,
        uri: String,
        auth: MounterAuth,
        auth_tx: mpsc::Sender<MounterAuth>,
    },
    NetworkError {
        mounter_key: MounterKey,
        uri: String,
        error: String,
    },
    NewItem {
        parent: PathBuf,
        name: String,
        dir: bool,
    },
    RunContextAction {
        action: usize,
        paths: Box<[PathBuf]>,
    },
    OpenWith {
        path: PathBuf,
        mime: mime_guess::Mime,
        selected: usize,
        store_opt: Option<Arc<MimeApp>>,
        search_app_name: String,
    },
    PermanentlyDelete {
        paths: Box<[PathBuf]>,
        guards: Vec<SourceGuard>,
    },
    TransferError(String),
    PaneTransfer {
        paths: Vec<PathBuf>,
        guards: Vec<SourceGuard>,
        source: String,
        destination: PathBuf,
        move_files: bool,
    },
    DeleteTrash {
        items: Vec<TrashItem>,
    },
    ChangeSidebarLabel {
        favorite: Favorite,
        label: String,
    },
    SavedSearch(SavedSearchEditor),
    RenameItem {
        from: PathBuf,
        parent: PathBuf,
        name: String,
        dir: bool,
    },
    Replace {
        request_id: widget::Id,
        operation_id: Option<u64>,
        from: Box<Item>,
        to: Box<Item>,
        can_apply_to_remaining: bool,
        apply_to_all: bool,
        can_replace: bool,
        tx: mpsc::Sender<ReplaceResult>,
    },
    SetExecutableAndLaunch {
        path: PathBuf,
    },
    FavoritePathError {
        path: PathBuf,
        entity: Entity,
    },
    FilePinUnavailable(Favorite),
}

#[derive(Clone, Debug)]
pub struct SavedSearchEditor {
    existing: Option<SavedSearch>,
    label: String,
    root: PathBuf,
    root_input: Option<String>,
    query: String,
    show_hidden: bool,
    preferences: SearchPreferences,
}

impl SavedSearchEditor {
    fn valid(&self) -> bool {
        !self.label.trim().is_empty()
            && !self.query.trim().is_empty()
            && self
                .root_input
                .as_ref()
                .is_none_or(|input| Path::new(input).is_absolute())
    }

    fn save(self) -> anyhow::Result<Vec<SavedSearchEntry>> {
        let expected = self.existing.clone();
        let search = match (self.existing, self.root_input) {
            (Some(mut search), None) => {
                search.label = self.label.trim().to_owned();
                search.query = self.query;
                search
            }
            (existing, root_input) => {
                let root = root_input.map_or(self.root, PathBuf::from);
                let mut search = SavedSearch::capture(
                    self.label,
                    &root,
                    self.query,
                    self.show_hidden,
                    self.preferences,
                )?;
                if let Some(existing) = existing {
                    search.id = existing.id;
                }
                search
            }
        };
        let store = SavedSearchStore::new()?;
        if let Some(expected) = expected {
            store.edit(&search, &expected)?;
        } else {
            store.save(&search)?;
        }
        Ok(store.load()?)
    }
}

pub struct DialogPages {
    pages: VecDeque<DialogPage>,
}

impl Default for DialogPages {
    fn default() -> Self {
        Self::new()
    }
}

impl DialogPages {
    pub const fn new() -> Self {
        Self {
            pages: VecDeque::new(),
        }
    }

    pub fn front(&self) -> Option<&DialogPage> {
        self.pages.front()
    }

    pub fn front_mut(&mut self) -> Option<&mut DialogPage> {
        self.pages.front_mut()
    }

    pub fn push_back(&mut self, page: DialogPage) -> Task<Message> {
        let first = self.pages.is_empty();
        self.pages.push_back(page);
        if first {
            Task::batch([
                Task::done(cosmic::Action::App(Message::DesktopDialogs(true))),
                self.focus_current_conflict(),
            ])
        } else {
            Task::none()
        }
    }

    pub fn push_front(&mut self, page: DialogPage) -> Task<Message> {
        let task = if self.pages.is_empty() {
            Task::done(cosmic::Action::App(Message::DesktopDialogs(true)))
        } else {
            Task::none()
        };
        self.pages.push_front(page);
        task
    }

    #[must_use]
    pub fn pop_front(&mut self) -> Option<(DialogPage, Task<Message>)> {
        let page = self.pages.pop_front()?;
        Some((page, self.after_front_changed()))
    }

    fn focus_current_conflict(&self) -> Task<Message> {
        match self.front() {
            Some(DialogPage::Replace { request_id, .. }) => focus(request_id.clone()),
            _ => Task::none(),
        }
    }

    fn after_front_changed(&self) -> Task<Message> {
        if self.pages.is_empty() {
            Task::done(cosmic::Action::App(Message::DesktopDialogs(false)))
        } else {
            self.focus_current_conflict()
        }
    }

    fn discard_conflicts(&mut self, id: Option<u64>) -> Task<Message> {
        let matches_job = |page: &DialogPage| {
            matches!(page, DialogPage::Replace { operation_id: Some(operation), .. }
                if id.is_none_or(|id| id == *operation))
        };
        let front_changed = self.front().is_some_and(matches_job);
        self.pages.retain(|page| !matches_job(page));
        if front_changed {
            self.after_front_changed()
        } else {
            Task::none()
        }
    }

    fn waiting_for_conflict(&self, id: u64) -> bool {
        self.pages.iter().any(|page| {
            matches!(page, DialogPage::Replace { operation_id: Some(operation), .. }
                if id == *operation)
        })
    }

    pub fn update_front(&mut self, page: DialogPage) {
        if !self.pages.is_empty() {
            self.pages[0] = page;
        }
    }
}

pub struct MounterData(MounterKey, MounterItem);

#[derive(Clone, Debug)]
pub enum WindowKind {
    Desktop(Entity),
    DesktopViewOptions,
    Dialogs(widget::Id),
    FileDialog(Option<Box<[PathBuf]>>),
    Preview(Option<Entity>, PreviewKind),
}

pub struct WatcherWrapper {
    watcher_opt: Option<Debouncer<RecommendedWatcher, RecommendedCache>>,
}

impl Clone for WatcherWrapper {
    fn clone(&self) -> Self {
        Self { watcher_opt: None }
    }
}

impl fmt::Debug for WatcherWrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatcherWrapper").finish()
    }
}

impl PartialEq for WatcherWrapper {
    fn eq(&self, _other: &Self) -> bool {
        false
    }
}

struct Window {
    kind: WindowKind,
    modifiers: Modifiers,
}

impl Window {
    fn new(kind: WindowKind) -> Self {
        Self {
            kind,
            modifiers: Modifiers::empty(),
        }
    }
}

const MAX_CLOSED_TABS: usize = 20;
const MIN_SPLIT_CONTENT_WIDTH: f32 = 620.0;

#[derive(Clone, Copy, Debug)]
struct ClosedTabView {
    view: tab::View,
    sort: (HeadingOptions, bool),
    search: Option<SearchPreferences>,
}

impl ClosedTabView {
    fn from_tab(tab: &Tab) -> Self {
        Self {
            view: tab.config.view,
            sort: (tab.sort_name, tab.sort_direction),
            search: tab.search_status().map(|status| SearchPreferences {
                order: status.order,
                filter: status.filter,
                traversal: status.traversal,
            }),
        }
    }

    fn restore(self, tab: &mut Tab) {
        tab.config.view = self.view;
        (tab.sort_name, tab.sort_direction) = self.sort;
        tab.reopened_sort_location = Some(tab.location.clone());
        if let Some(preferences) = self.search {
            tab.restore_search_preferences(preferences);
        }
    }
}

#[derive(Clone, Debug)]
struct ClosedTab {
    location: Location,
    view: ClosedTabView,
    directory_identity: Option<DirectoryIdentity>,
    saved_root: Option<SavedSearchRoot>,
    anchor: Option<ScrollAnchor>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PanePair {
    left: Entity,
    right: Entity,
}

impl PanePair {
    fn other(self, entity: Entity) -> Option<Entity> {
        if self.left == entity {
            Some(self.right)
        } else if self.right == entity {
            Some(self.left)
        } else {
            None
        }
    }

    fn activate(&mut self, previous: Entity, incoming: Entity) {
        if self.other(incoming).is_none() {
            if previous == self.left {
                self.left = incoming;
            } else if previous == self.right {
                self.right = incoming;
            }
        }
    }
}

#[derive(Clone, Debug)]
enum PendingTabLocation {
    Workspace(WorkspaceTab),
    CommandLine(PathBuf),
    Reopen(Box<ClosedTab>),
}

#[derive(Clone, Debug)]
pub struct ResolvedWorkspaceTab {
    location: Location,
    search: Option<SavedSearch>,
    selected_path: Option<PathBuf>,
    scanned: Option<ScannedLocation>,
    directory_identity: Option<DirectoryIdentity>,
}

impl ClosedTab {
    fn from_tab(tab: &Tab, saved_root: Option<SavedSearchRoot>) -> Option<Self> {
        if !matches!(tab.mode, tab::Mode::App) || matches!(tab.location, Location::Desktop(..)) {
            return None;
        }
        Some(Self {
            location: tab.location.clone(),
            view: ClosedTabView::from_tab(tab),
            directory_identity: tab.directory_identity.clone(),
            saved_root,
            anchor: tab.capture_scroll_anchor(),
        })
    }

    fn placeholder(&self) -> Location {
        match &self.location {
            Location::Search(SearchLocation::Path(path), ..) => Location::Path(path.clone()),
            Location::Search(SearchLocation::Recents, ..) => Location::Recents,
            Location::Search(SearchLocation::Trash, ..) => Location::Trash,
            location => location.clone(),
        }
    }

    fn revalidate(&self) -> io::Result<Location> {
        let Some(path) = self.location.path_opt() else {
            return Ok(self.location.clone());
        };
        let resolved = if let Some(identity) = &self.directory_identity {
            identity.revalidate()?
        } else if let Some(root) = &self.saved_root {
            root.revalidate()?
        } else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        if resolved != *path {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(self.location.clone())
    }
}

#[derive(Default)]
struct ClosedTabs(VecDeque<ClosedTab>);

impl ClosedTabs {
    fn push(&mut self, tab: ClosedTab) {
        if self.0.len() == MAX_CLOSED_TABS {
            self.0.pop_front();
        }
        self.0.push_back(tab);
    }

    fn pop(&mut self) -> Option<ClosedTab> {
        self.0.pop_back()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod closed_tab_tests {
    use super::*;

    fn app_for_tabs() -> App {
        App::init(
            Core::default(),
            Flags {
                config_handler: None,
                config: Config::default(),
                state_handler: None,
                state: State::default(),
                mode: Mode::App,
                locations: Vec::new(),
                uris: Vec::new(),
                explicit_launch: true,
            },
        )
        .0
    }

    #[tokio::test]
    async fn conflict_responses_cannot_answer_the_next_transfer() -> io::Result<()> {
        let mut app = app_for_tabs();
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("report.txt");
        fs::write(&path, b"original")?;
        let item = item_from_path(path, IconSizes::default()).map_err(io::Error::other)?;

        let mut prompts = Vec::new();
        for id in [10, 11, 12] {
            let operation = Operation::Copy {
                paths: vec![],
                to: fixture.path().to_path_buf(),
            };
            app.pending_operations
                .insert(id, (operation, Controller::for_operation(id)));
            let (tx, rx) = mpsc::channel(1);
            let request_id = widget::Id::unique();
            let _ = app.push_dialog(
                DialogPage::Replace {
                    request_id: request_id.clone(),
                    operation_id: Some(id),
                    from: Box::new(item.clone()),
                    to: Box::new(item.clone()),
                    can_apply_to_remaining: id != 12,
                    apply_to_all: false,
                    can_replace: true,
                    tx,
                },
                None,
            );
            prompts.push((request_id, rx));
            assert!(app.dialog_pages.waiting_for_conflict(id));
        }

        let _ = app.update(Message::PendingCancel(11));
        assert!(!app.dialog_pages.waiting_for_conflict(11));
        assert!(matches!(
            prompts[1].1.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        let _ = app.update(Message::ReplaceScope(prompts[0].0.clone(), true));
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::Replace {
                apply_to_all: true,
                ..
            })
        ));
        let _ = app.update(Message::ReplaceResult(
            prompts[0].0.clone(),
            ReplaceResult::Skip(true),
        ));
        let _ = app.update(Message::ReplaceResult(
            prompts[0].0.clone(),
            ReplaceResult::Replace(true),
        ));
        let _ = app.update(Message::ReplaceScope(prompts[2].0.clone(), true));
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::Replace {
                operation_id: Some(12),
                apply_to_all: false,
                ..
            })
        ));
        assert!(matches!(
            prompts[2].1.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        Ok(())
    }

    async fn deliver_tab_results(app: &mut App, tasks: Task<Message>) {
        use cosmic::iced::futures::StreamExt;

        if let Some(mut actions) = task::into_stream(tasks) {
            while let Some(action) = actions.next().await {
                if let iced::runtime::Action::Output(cosmic::Action::App(
                    message @ (Message::TabRescan(..)
                    | Message::WorkspaceTabResolved(..)
                    | Message::FilePinOpened(..)
                    | Message::FilePinsMoved(..)),
                )) = action
                {
                    let _ = app.update(message);
                }
            }
        }
    }

    #[tokio::test]
    async fn app_escape_cancels_its_search_preedit_before_leaving_search() {
        let mut app = app_for_tabs();
        let window = WindowId::unique();
        app.core.set_main_window_id(Some(window));
        let _ = app.search_set_active(Some("committed".into()));

        let _ = app.update(Message::SearchPreedit(WindowId::unique(), true));
        assert!(!app.search_composing);
        let _ = app.update(Message::SearchInputFocus(false));
        let _ = app.update(Message::SearchPreedit(window, true));
        assert!(!app.search_composing);

        let _ = app.update(Message::SearchInputFocus(true));
        let _ = app.update(Message::SearchPreedit(window, true));
        assert!(app.search_composing);
        let _ = app.on_escape();
        assert_eq!(app.search_get(), Some("committed"));
        assert!(!app.search_composing);
        let _ = app.on_escape();
        assert!(app.search_get().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_placeholder_rejects_paste_new_items_and_drops() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("restored");
        let usable = fixture.path().join("usable");
        fs::create_dir(&path)?;
        fs::create_dir(&usable)?;
        let locator = SavedSearchRoot::capture(&path)?;
        fs::rename(&path, fixture.path().join("original"))?;
        fs::create_dir(&path)?;
        let error = locator.revalidate().unwrap_err().kind();
        let source = fixture.path().join("source.txt");
        fs::write(&source, "source")?;

        let mut app = app_for_tabs();
        let (usable_tab, _) = app.open_tab_entity(
            Location::Path(usable.clone()),
            false,
            None,
            widget::Id::unique(),
            None,
            None,
            false,
        );
        let workspace = WorkspaceSnapshot::new(
            vec![WorkspaceTab {
                locator: WorkspaceLocator::Folder(locator),
                title: "Restored".into(),
                view: tab::View::List,
                sort: (HeadingOptions::Name, true),
            }],
            0,
        )
        .unwrap();
        let restore = app.restore_workspace_snapshot(workspace);
        let entity = app.tab_model.active();
        app.clipboard_cache = ClipboardCache::Text(ClipboardPasteText {
            data: "pasted text".into(),
        });
        let file_drop = ClipboardPaste {
            paths: vec![source],
            kind: ClipboardKind::Copy,
        };
        let try_writes = |app: &mut App| {
            let _ = app.update(Message::Paste(None));
            let _ = app.update(Message::NewItem(None, false));
            let _ = app.update(Message::NewItem(None, true));
            let _ = app.update(Message::DndDropTab(
                entity,
                Some(file_drop.clone()),
                DndAction::Copy,
            ));
            let _ = app.update(Message::TabMessage(
                Some(entity),
                tab::Message::Drop(Some((Location::Path(path.clone()), file_drop.clone()))),
            ));
            assert!(app.pending_operations.is_empty());
            assert!(app.dialog_pages.front().is_none());
            assert!(fs::read_dir(&path).unwrap().next().is_none());
        };
        try_writes(&mut app);

        deliver_tab_results(&mut app, restore).await;
        assert_eq!(
            app.tab_model.data::<Tab>(entity).unwrap().storage_error,
            Some(error)
        );
        try_writes(&mut app);

        let _ = app.update(Message::Paste(Some(usable_tab)));
        assert_eq!(fs::read_dir(usable)?.count(), 1);
        let _ = app.update(Message::TabMessage(Some(entity), tab::Message::Reload));
        assert!(
            app.tab_model
                .data::<Tab>(entity)
                .unwrap()
                .storage_scans
                .is_pending()
        );
        let _ = app.update(Message::TabDiscard(entity));
        assert!(!app.pending_tab_locations.contains_key(&entity));
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reopening_validates_the_folder_and_keeps_live_search_preferences() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("folder");
        let original = fixture.path().join("original");
        let file = path.join("budget.txt");
        fs::create_dir(&path)?;
        fs::write(&file, "original")?;

        let mut app = app_for_tabs();
        let (entity, load) = app.open_tab_entity(
            Location::Path(path.clone()),
            true,
            None,
            widget::Id::unique(),
            None,
            None,
            false,
        );
        deliver_tab_results(&mut app, load).await;
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        assert!(tab.directory_identity.is_some());
        tab.config.view = tab::View::Grid;
        (tab.sort_name, tab.sort_direction) = (HeadingOptions::Size, false);
        tab.select_paths(vec![file]);
        assert_eq!(tab.selected_locations().len(), 1);
        let _ = app.update(Message::TabClose(Some(entity)));

        fs::rename(&path, &original)?;
        let missing = app.update(Message::TabReopen);
        let entity = app.tab_model.active();
        assert!(app.pending_tab_locations.contains_key(&entity));
        deliver_tab_results(&mut app, missing).await;
        assert_cannot_browse(&app, entity);
        fs::create_dir(&path)?;
        let replaced = app.update(Message::TabMessage(Some(entity), tab::Message::Reload));
        deliver_tab_results(&mut app, replaced).await;
        assert_cannot_browse(&app, entity);

        fs::remove_dir(&path)?;
        fs::rename(&original, &path)?;
        let available = app.update(Message::TabMessage(Some(entity), tab::Message::Reload));
        deliver_tab_results(&mut app, available).await;
        let tab = app.resolved_tab(entity).unwrap();
        assert_eq!(tab.config.view, tab::View::Grid);
        assert_eq!(
            (tab.sort_name, tab.sort_direction),
            (HeadingOptions::Size, false)
        );
        assert_eq!(tab.history, [tab.location.clone()]);
        assert!(tab.selected_locations().is_empty());
        assert_eq!(tab.items_opt().unwrap().len(), 1);

        let _ = app.search_set(entity, Some("budget".into()), None);
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        let preferences = SearchPreferences {
            order: tab::SearchOrder::Modified,
            traversal: tab::SearchTraversal::CurrentFolder,
            ..SearchPreferences::default()
        };
        tab.restore_search_preferences(preferences);
        let _ = app.update(Message::TabClose(Some(entity)));
        let reopened_search = app.update(Message::TabReopen);
        let entity = app.tab_model.active();
        assert!(
            app.tab_model
                .data::<Tab>(entity)
                .unwrap()
                .search_status()
                .is_none()
        );
        deliver_tab_results(&mut app, reopened_search).await;
        let tab = app.resolved_tab(entity).unwrap();
        assert!(
            matches!(&tab.location, Location::Search(SearchLocation::Path(root), query, ..) if root == &path && query == "budget")
        );
        let status = tab.search_status().unwrap();
        assert_eq!(status.traversal, preferences.traversal);
        assert_eq!(status.order, preferences.order);
        assert!(tab.selected_locations().is_empty());
        assert_eq!(tab.history, [tab.location.clone()]);
        Ok(())
    }

    #[cfg(unix)]
    fn assert_cannot_browse(app: &App, entity: Entity) {
        assert!(app.resolved_tab(entity).is_none());
        assert!(app.pending_tab_locations.contains_key(&entity));
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        assert_eq!(tab.storage_error, Some(io::ErrorKind::NotFound));
        assert!(tab.items_opt().is_none());
        assert!(tab.selected_locations().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn guarded_pin_follows_an_observed_move_and_requires_explicit_reselection()
    -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let original = fixture.path().join("original.txt");
        let moved = fixture.path().join("moved.txt");
        let chosen = fixture.path().join("chosen.txt");
        fs::write(&original, "original")?;
        let mut app = app_for_tabs();
        let (entity, load) = app.open_tab_entity(
            Location::Path(fixture.path().to_path_buf()),
            true,
            None,
            widget::Id::unique(),
            None,
            None,
            false,
        );
        deliver_tab_results(&mut app, load).await;
        app.tab_model
            .data_mut::<Tab>(entity)
            .unwrap()
            .select_paths(vec![original.clone()]);
        let _ = app.update(Message::AddToSidebar(Some(entity)));
        let pin_at =
            |app: &App, path: &Path| {
                app.config.favorites.iter().find(|favorite|
                matches!(favorite, Favorite::PinnedFile { path: pinned, identity: Some(_), .. }
                    if Path::new(pinned) == path)
            ).cloned().expect("verified file pin")
            };
        let original_pin = pin_at(&app, &original);

        // A reported move for an unrelated replacement cannot move the reference.
        fs::write(&moved, "unrelated")?;
        let unrelated = app.update_favorites(&[(&original, &moved)]);
        deliver_tab_results(&mut app, unrelated).await;
        assert_eq!(pin_at(&app, &original), original_pin);
        fs::remove_file(&moved)?;

        fs::rename(&original, &moved)?;
        let update = app.update_favorites(&[(&original, &moved)]);
        deliver_tab_results(&mut app, update).await;
        let pin = pin_at(&app, &moved);
        let row = app
            .nav_model
            .iter()
            .find(|&row| app.nav_model.data::<Favorite>(row) == Some(&pin))
            .unwrap();
        assert!(app.nav_model.data::<Location>(row).is_none());

        fs::rename(&moved, fixture.path().join("retired.txt"))?;
        fs::write(&moved, "replacement")?;
        let open = app.on_nav_select(row);
        deliver_tab_results(&mut app, open).await;
        assert!(
            matches!(app.dialog_pages.front(), Some(DialogPage::FilePinUnavailable(favorite)) if favorite == &pin)
        );
        let _ = app.update(Message::DialogCancel);

        fs::write(&chosen, "chosen")?;
        let identity = FilePinIdentity::capture(&chosen)?;
        let _ = app.update(Message::FilePinRebound(pin, chosen.clone(), Ok(identity)));
        let rebound = pin_at(&app, &chosen);
        let _ = app.update(Message::RemoveFilePin(rebound.clone()));
        assert!(!app.config.favorites.contains(&rebound));
        assert_eq!(fs::read_to_string(chosen)?, "chosen");
        assert_eq!(fs::read_to_string(moved)?, "replacement");
        Ok(())
    }

    #[test]
    fn selecting_a_third_tab_replaces_only_the_active_pane() {
        let mut tabs = segmented_button::SingleSelectModel::default();
        let left = tabs.insert().id();
        let right = tabs.insert().id();
        let replacement = tabs.insert().id();
        let mut panes = PanePair { left, right };

        panes.activate(left, right);
        assert_eq!(panes, PanePair { left, right });
        assert_eq!(panes.other(right), Some(left));
        panes.activate(right, replacement);
        assert_eq!(panes.left, left);
        assert_eq!(panes.right, replacement);
        assert_eq!(panes.other(replacement), Some(left));
        assert_eq!(panes.other(right), None);
    }

    #[tokio::test]
    async fn split_view_pastes_in_the_active_pane_and_rejects_direct_drop_to_the_other()
    -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let left_path = fixture.path().join("left");
        let right_path = fixture.path().join("right");
        fs::create_dir(&left_path)?;
        fs::create_dir(&right_path)?;
        let seed = left_path.join("seed.txt");
        fs::write(&seed, "source")?;

        let mut app = app_for_tabs();
        let (left, _) = app.open_tab_entity(
            Location::Path(left_path.clone()),
            true,
            None,
            widget::Id::unique(),
            None,
            None,
            false,
        );
        let (right, _) = app.open_tab_entity(
            Location::Path(right_path.clone()),
            false,
            None,
            widget::Id::unique(),
            None,
            None,
            false,
        );
        app.split_panes = Some(PanePair { left, right });
        let payload = ClipboardPaste {
            paths: vec![seed],
            kind: ClipboardKind::Copy,
        };
        let _ = app.update(Message::TabMessage(
            Some(right),
            tab::Message::Drop(Some((Location::Path(right_path.clone()), payload.clone()))),
        ));
        let _ = app.update(Message::DndDropTab(right, Some(payload), DndAction::Copy));
        assert!(app.pending_operations.is_empty());
        assert!(right_path.read_dir()?.next().is_none());

        app.clipboard_cache = ClipboardCache::Text(ClipboardPasteText {
            data: "left".into(),
        });
        let _ = app.update(Message::Paste(None));
        assert_eq!(left_path.read_dir()?.count(), 2);
        assert!(right_path.read_dir()?.next().is_none());
        let _ = app.update(Message::FocusOtherPane);
        assert_eq!(app.tab_model.active(), right);
        app.clipboard_cache = ClipboardCache::Text(ClipboardPasteText {
            data: "right".into(),
        });
        let _ = app.update(Message::Paste(None));
        let pasted = right_path.read_dir()?.next().unwrap()?.path();
        assert_eq!(fs::read_to_string(pasted)?, "right");
        assert_eq!(left_path.read_dir()?.count(), 2);
        Ok(())
    }

    #[test]
    fn closed_tabs_reopen_latest_first_and_discard_oldest() {
        let mut stack = ClosedTabs::default();
        assert!(stack.pop().is_none());
        for index in 0..=MAX_CLOSED_TABS {
            stack.push(ClosedTab {
                location: Location::Path(PathBuf::from(format!("folder-{index}"))),
                view: ClosedTabView {
                    view: tab::View::List,
                    sort: (HeadingOptions::Name, true),
                    search: None,
                },
                directory_identity: None,
                saved_root: None,
                anchor: None,
            });
        }

        for index in (1..=MAX_CLOSED_TABS).rev() {
            let reopened = stack.pop().expect("recently closed folder");
            assert_eq!(
                reopened.location,
                Location::Path(PathBuf::from(format!("folder-{index}")))
            );
        }
        assert!(stack.is_empty());
    }

    #[test]
    fn closed_tab_snapshot_restores_presentation_with_fresh_navigation() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let selected_path = fixture.path().join("selected.txt");
        fs::write(&selected_path, "")?;
        let location = Location::Path(fixture.path().to_path_buf());
        let make_tab = |location| {
            Tab::new(
                location,
                TabConfig::default(),
                crate::config::ThumbCfg::default(),
                None,
                widget::Id::unique(),
                None,
            )
        };
        let mut original = make_tab(location);
        original.config.view = tab::View::Grid;
        (original.sort_name, original.sort_direction) = (HeadingOptions::Size, false);
        original.history.insert(0, Location::Trash);
        original.history_i = 1;
        original.edit_location = Some(original.location.clone().into());
        original.gallery = true;
        original.set_items(vec![
            item_from_path(&selected_path, IconSizes::default()).map_err(io::Error::other)?,
        ]);
        original.select_paths(vec![selected_path]);
        assert_eq!(original.selected_locations().len(), 1);

        let snapshot = ClosedTab::from_tab(&original, None).expect("app tab is eligible");
        let mut reopened = make_tab(snapshot.location);
        snapshot.view.restore(&mut reopened);
        assert_eq!(reopened.config.view, tab::View::Grid);
        assert_eq!(reopened.sort_name, HeadingOptions::Size);
        assert!(!reopened.sort_direction);
        assert_eq!(reopened.history, [reopened.location.clone()]);
        assert_eq!(reopened.history_i, 0);
        assert!(reopened.selected_locations().is_empty());
        assert!(reopened.items_opt().is_none());
        assert!(reopened.edit_location.is_none());
        assert!(!reopened.gallery);

        original.mode = tab::Mode::Desktop;
        assert!(ClosedTab::from_tab(&original, None).is_none());
        original.mode = tab::Mode::Dialog(DialogKind::OpenFile);
        assert!(ClosedTab::from_tab(&original, None).is_none());
        Ok(())
    }
}

#[cfg(feature = "a11y")]
enum OperationOutcome {
    Completed,
    Failed,
    Cancelled,
}

#[cfg(feature = "a11y")]
struct OperationAnnouncement {
    id: widget::Id,
    visible_text: String,
    first: String,
    completed: usize,
    failed: usize,
    cancelled: usize,
}

#[cfg(feature = "a11y")]
impl OperationAnnouncement {
    fn new() -> Self {
        Self {
            id: widget::Id::unique(),
            visible_text: String::new(),
            first: String::new(),
            completed: 0,
            failed: 0,
            cancelled: 0,
        }
    }

    fn count(&self) -> usize {
        self.completed + self.failed + self.cancelled
    }

    fn queue(
        &mut self,
        outcome: OperationOutcome,
        description: impl FnOnce() -> String,
    ) -> Task<Message> {
        let start = self.count() == 0;
        match outcome {
            OperationOutcome::Completed => self.completed += 1,
            OperationOutcome::Failed => self.failed += 1,
            OperationOutcome::Cancelled => self.cancelled += 1,
        }
        if !start {
            return Task::none();
        }
        self.first = description();
        // Clear the previous polite update first so repeating the same operation
        // can still announce its next result.
        self.visible_text.clear();
        Task::perform(
            async { tokio::time::sleep(Duration::from_millis(200)).await },
            |_| cosmic::Action::App(Message::AnnounceOperations),
        )
    }

    fn publish(&mut self) {
        self.visible_text = if self.count() == 1 {
            std::mem::take(&mut self.first)
        } else {
            fl!(
                "operation-announcement-batch",
                completed = self.completed,
                failed = self.failed,
                cancelled = self.cancelled
            )
        };
        self.completed = 0;
        self.failed = 0;
        self.cancelled = 0;
    }
}

// The [`App`] stores application-specific state.
pub struct App {
    core: Core,
    about: About,
    nav_bar_context_id: segmented_button::Entity,
    nav_model: segmented_button::SingleSelectModel,
    sidebar_storage: SidebarStorage,
    trash_icon_requests: StorageRequests,
    trash_is_empty: bool,
    tab_model: segmented_button::Model<segmented_button::SingleSelect>,
    closed_tabs: ClosedTabs,
    split_panes: Option<PanePair>,
    split_views_visible: Cell<bool>,
    saved_searches: Vec<SavedSearchEntry>,
    pending_tab_locations: FxHashMap<Entity, PendingTabLocation>,
    owns_workspace: bool,
    workspace_clear_pending: bool,
    workspace_window_closing: bool,
    config_handler: Option<cosmic_config::Config>,
    state_handler: Option<cosmic_config::Config>,
    config: Config,
    state: State,
    mode: Mode,
    app_themes: Vec<String>,
    compio_tx: mpsc::Sender<Pin<Box<dyn Future<Output = ()> + Send>>>,
    context_page: ContextPage,
    dialog_pages: DialogPages,
    dialog_text_input: widget::Id,
    key_binds: HashMap<KeyBind, Action>,
    margin: FxHashMap<window::Id, (f32, f32, f32, f32)>,
    mime_app_cache: MimeAppCache,
    modifiers: Modifiers,
    mounter_items: FxHashMap<MounterKey, MounterItems>,
    must_save_sort_names: bool,
    network_drive_connecting: Option<(MounterKey, String)>,
    network_drive_input: String,
    #[cfg(feature = "notify")]
    notification_opt: Option<Arc<std::sync::Mutex<notify_rust::NotificationHandle>>>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    overlap: FxHashMap<String, (window::Id, Rectangle)>,
    pending_operation_id: u64,
    compact_details_close_id: widget::Id,
    pending_operations: BTreeMap<u64, (Operation, Controller)>,
    progress_operations: BTreeSet<u64>,
    complete_operations: BTreeMap<u64, Operation>,
    failed_operations: BTreeMap<u64, (Operation, Controller, String)>,
    cancelled_transfers: BTreeMap<u64, (Operation, usize, Vec<PathBuf>)>,
    #[cfg(feature = "a11y")]
    operation_announcement: OperationAnnouncement,
    search_id: widget::Id,
    search_focused: bool,
    search_composing: bool,
    size: Option<Size>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    layer_sizes: FxHashMap<window::Id, Size>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    surface_ids: FxHashMap<WlOutput, WindowId>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    surface_names: FxHashMap<WindowId, String>,
    toasts: widget::toaster::Toasts<Message>,
    watcher_opt: Option<(
        Debouncer<RecommendedWatcher, RecommendedCache>,
        FxHashSet<PathBuf>,
    )>,
    windows: FxHashMap<window::Id, Window>,
    nav_dnd_hover: Option<(Location, Instant)>,
    tab_dnd_hover: Option<(Entity, Instant)>,
    type_select_prefix: String,
    type_select_last_key: Option<Instant>,
    nav_drag_id: DragId,
    tab_drag_id: DragId,
    auto_scroll_speed: Option<i16>,
    file_dialog_opt: Option<Dialog<Message>>,
    file_dialog_source_guards: Vec<SourceGuard>,
    destination_dialog_id: u64,
    cut_source_guards: Vec<SourceGuard>,
    clipboard_cache: ClipboardCache,
}

impl App {
    fn uses_compact_details(&self) -> bool {
        matches!(self.mode, Mode::App)
            && self.core.window.show_context
            && matches!(self.context_page, ContextPage::Preview(..))
            && self.size.map_or_else(
                || self.core.is_condensed(),
                |size| {
                    size.width
                        < if self.split_panes.is_some() {
                            1160.0
                        } else {
                            920.0
                        }
                },
            )
    }

    fn focus_compact_details(&self) -> Task<Message> {
        if self.uses_compact_details()
            && self.dialog_pages.front().is_none()
            && !self
                .tab_model
                .active_data::<Tab>()
                .is_some_and(|tab| tab.gallery)
        {
            focus(self.compact_details_close_id.clone())
        } else {
            Task::none()
        }
    }

    fn focus_active_file(&self) -> Task<Message> {
        self.tab_model
            .active_data::<Tab>()
            .and_then(Tab::select_focus_id)
            .map_or_else(Task::none, focus)
    }

    /// Returns true if the clipboard cache contains pasteable content
    fn clipboard_has_content(&self) -> bool {
        !matches!(self.clipboard_cache, ClipboardCache::Empty)
    }

    fn push_dialog(&mut self, page: DialogPage, focus_id: Option<widget::Id>) -> Task<Message> {
        if let DialogPage::Replace {
            operation_id: Some(id),
            ..
        } = &page
            && self
                .pending_operations
                .get(id)
                .is_none_or(|(_, controller)| controller.is_cancelled())
        {
            return Task::none();
        }
        let t = self.dialog_pages.push_back(page);
        if let Some(focus_id) = focus_id {
            Task::batch([t, focus(focus_id)])
        } else {
            t
        }
    }

    fn open_file(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        let mut tasks = Vec::new();

        // Associate all paths to its MIME type
        // This allows handling paths as groups if possible, such as launching a single video
        // player that is passed every path.
        let mut groups: FxHashMap<Mime, Vec<PathBuf>> = FxHashMap::default();
        let mut all_archives = true;
        let supported_archive_types = crate::archive::SUPPORTED_ARCHIVE_TYPES;
        for (mime, path) in paths.iter().map(|path| {
            (
                mime_icon::mime_for_path(path, None, false),
                path.as_ref().to_owned(),
            )
        }) {
            if all_archives && !supported_archive_types.iter().copied().any(|t| mime == t) {
                all_archives = false;
            }
            groups.entry(mime).or_default().push(path);
        }

        if all_archives {
            // Use extract to dialog if all selected paths are supported archives
            return self.extract_to(paths);
        }

        'outer: for (mime, paths) in groups {
            log::debug!("Attempting to launch app\n\tfor: {mime}\n\twith: {paths:?}");

            // First launch apps that can be launched directly
            if mime == "application/x-desktop" {
                #[cfg(feature = "desktop")]
                {
                    // Try opening desktop application
                    Self::launch_desktop_entries(&paths);
                    continue;
                }
            } else if mime == "application/x-executable" || mime == "application/vnd.appimage" {
                // Try opening executable
                for path in paths {
                    let mut command = std::process::Command::new(&path);
                    match spawn_detached(&mut command) {
                        Ok(()) => {}
                        Err(err) => match err.kind() {
                            io::ErrorKind::PermissionDenied => {
                                // If permission is denied, try marking as executable, then running
                                tasks.push(self.push_dialog(
                                    DialogPage::SetExecutableAndLaunch { path },
                                    Some(SET_EXECUTABLE_AND_LAUNCH_CONFIRM_BUTTON_ID.clone()),
                                ));
                            }
                            _ => {
                                log::warn!("failed to execute {}: {}", path.display(), err);
                            }
                        },
                    }
                }
                continue;
            }

            // Try mime apps, which should be faster than xdg-open
            if self.launch_from_mime_cache(&mime, &paths) {
                continue;
            }

            // loop through subclasses if available
            if let Some(mime_sub_classes) = mime_icon::parent_mime_types(&mime) {
                for sub_class in mime_sub_classes {
                    if self.launch_from_mime_cache(&sub_class, &paths) {
                        continue 'outer;
                    }
                }
            }

            // Fall back to using open crate
            for path in paths {
                match open::that_detached(&path) {
                    Ok(()) => {
                        if self.config.show_recents {
                            let _ = recently_used_xbel::update_recently_used(
                                &path,
                                Self::APP_ID.to_string(),
                                "cosmic-files".to_string(),
                                None,
                            );
                        }
                    }
                    Err(err) => {
                        log::warn!("failed to open {}: {}", path.display(), err);
                    }
                }
            }
        }

        Task::batch(tasks)
    }

    #[cfg(feature = "desktop")]
    fn launch_desktop_entries(paths: &[impl AsRef<Path>]) {
        use cosmic::desktop::fde::DesktopEntry;
        let locales = cosmic::desktop::fde::get_languages_from_env();

        for path in paths.iter().map(AsRef::as_ref) {
            match DesktopEntry::from_path::<&str>(path, None) {
                Ok(entry) => match entry.exec() {
                    Some(exec) => {
                        match mime_app::exec_to_command(
                            exec,
                            entry.name(&locales).as_deref().unwrap_or_default(),
                            Some(path),
                            &[] as &[&str; 0],
                        ) {
                            Some(commands) => {
                                let cwd_opt = entry.desktop_entry("Path");

                                for mut command in commands {
                                    if let Some(cwd) = cwd_opt {
                                        command.current_dir(cwd);
                                    }

                                    if let Err(err) = spawn_detached(&mut command) {
                                        log::warn!("failed to execute {}: {}", path.display(), err);
                                    }
                                }
                            }
                            None => {
                                log::warn!(
                                    "failed to parse {}: invalid Desktop Entry/Exec",
                                    path.display()
                                );
                            }
                        }
                    }
                    None => {
                        log::warn!(
                            "failed to parse {}: missing Desktop Entry/Exec",
                            path.display()
                        );
                    }
                },
                Err(err) => {
                    log::warn!("failed to parse {}: {}", path.display(), err);
                }
            }
        }
    }

    fn launch_from_mime_cache<P>(&self, mime: &Mime, paths: &[P]) -> bool
    where
        P: std::fmt::Debug + AsRef<Path> + AsRef<std::ffi::OsStr>,
    {
        for app in self.mime_app_cache.get(mime) {
            let Some(commands) = app.command(paths) else {
                continue;
            };
            let len = commands.len();

            for (i, mut command) in commands.into_iter().enumerate() {
                match spawn_detached(&mut command) {
                    Ok(()) => {
                        if self.config.show_recents {
                            for path in paths {
                                let _ = recently_used_xbel::update_recently_used(
                                    &path.into(),
                                    Self::APP_ID.to_string(),
                                    "cosmic-files".to_string(),
                                    None,
                                );
                            }
                        }

                        return true;
                    }
                    Err(err) => {
                        // More than one command: The app doesn't support lists of paths so each command
                        // is associated with one instance
                        //
                        // One command: Attempted to launch one app with multiple paths
                        let path = if len > 1 {
                            format!("{:?}", paths.get(i))
                        } else {
                            format!("{paths:?}")
                        };
                        log::warn!("failed to open {:?} with {:?}: {}", path, app.id, err);
                    }
                }
            }
        }

        // No app matched for mimes and paths
        false
    }

    #[cfg(feature = "desktop")]
    fn exec_entry_action(entry: &cosmic::desktop::DesktopEntryData, action: usize) {
        if let Some(action) = entry.desktop_actions.get(action) {
            // Largely copied from COSMIC app library
            let mut exec = shlex::Shlex::new(&action.exec);
            match exec.next() {
                Some(cmd) if !cmd.contains('=') => {
                    let mut proc = tokio::process::Command::new(cmd);
                    proc.args(exec.filter(|arg| !arg.starts_with('%')));
                    let _ = proc.spawn();
                }
                _ => (),
            }
        } else {
            log::warn!(
                "Invalid actions index `{action}` for desktop entry {}",
                entry.name
            );
        }
    }

    fn path_selection_dialog(
        &mut self,
        paths: &[impl AsRef<Path>],
        kind: DialogKind,
        on_result: impl Fn(u64, DialogResult) -> Message + 'static,
        title: impl Into<String>,
        accept_label: impl AsRef<str>,
    ) -> Task<Message> {
        self.file_dialog_source_guards.clear();
        if let Some(destination) = paths
            .first()
            .and_then(|first| first.as_ref().parent())
            .map(Path::to_path_buf)
        {
            self.destination_dialog_id = self.destination_dialog_id.wrapping_add(1);
            let id = self.destination_dialog_id;
            let mut tasks = Vec::new();
            if let Some(old_dialog) = self.file_dialog_opt.take() {
                let old_id = old_dialog.window_id();
                self.windows.remove(&old_id);
                tasks.push(window::close(old_id));
            }
            let (mut dialog, dialog_task) = Dialog::new(
                DialogSettings::new().kind(kind).path(destination),
                Message::FileDialogMessage,
                move |result| on_result(id, result),
            );
            let set_title_task = dialog.set_title(title);
            dialog.set_accept_label(accept_label);
            self.windows.insert(
                dialog.window_id(),
                Window::new(WindowKind::FileDialog(Some(
                    paths.iter().map(|x| x.as_ref().to_path_buf()).collect(),
                ))),
            );
            self.file_dialog_opt = Some(dialog);
            tasks.push(set_title_task);
            tasks.push(dialog_task);
            Task::batch(tasks)
        } else {
            Task::none()
        }
    }

    fn extract_to(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        self.path_selection_dialog(
            paths,
            DialogKind::OpenFolder,
            Message::ExtractToResult,
            fl!("extract-to-title"),
            fl!("extract-here"),
        )
    }

    fn move_to(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        self.path_selection_dialog(
            paths,
            DialogKind::OpenFolder,
            Message::MoveToResult,
            fl!("move-to-title"),
            fl!("move-to-button-label"),
        )
    }

    fn copy_to(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        self.path_selection_dialog(
            paths,
            DialogKind::OpenFolder,
            Message::CopyToResult,
            fl!("copy-to-title"),
            fl!("copy-to-button-label"),
        )
    }

    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    fn handle_overlap(&mut self) {
        let mut overlaps: FxHashMap<_, _> = self
            .windows
            .keys()
            .map(|k| (*k, (0., 0., 0., 0.)))
            .collect();
        let mut sorted_overlaps: Box<[_]> = self.overlap.values().collect();
        sorted_overlaps
            .sort_by(|a, b| (b.1.width * b.1.height).total_cmp(&(a.1.width * b.1.height)));

        for (w_id, overlap) in sorted_overlaps {
            let Some((bl, br, tl, tr, size)) = self.layer_sizes.get(w_id).map(|s| {
                (
                    Rectangle::new(
                        Point::new(0., s.height / 2.),
                        Size::new(s.width / 2., s.height / 2.),
                    ),
                    Rectangle::new(
                        Point::new(s.width / 2., s.height / 2.),
                        Size::new(s.width / 2., s.height / 2.),
                    ),
                    Rectangle::new(Point::new(0., 0.), Size::new(s.width / 2., s.height / 2.)),
                    Rectangle::new(
                        Point::new(s.width / 2., 0.),
                        Size::new(s.width / 2., s.height / 2.),
                    ),
                    *s,
                )
            }) else {
                continue;
            };
            let tl = tl.intersects(overlap);
            let tr = tr.intersects(overlap);
            let bl = bl.intersects(overlap);
            let br = br.intersects(overlap);
            let Some((top, left, bottom, right)) = overlaps.get_mut(w_id) else {
                continue;
            };
            if tl && tr {
                *top += overlap.height;
            }
            if tl && bl {
                *left += overlap.width;
            }
            if bl && br {
                *bottom += overlap.height;
            }
            if tr && br {
                *right += overlap.width;
            }

            let min_dim =
                if overlap.width / size.width.max(1.) > overlap.height / size.height.max(1.) {
                    (0., overlap.height)
                } else {
                    (overlap.width, 0.)
                };
            // just one quadrant with overlap
            if tl && !(tr || bl) {
                *top += min_dim.1;
                *left += min_dim.0;
            }
            if tr && !(tl || br) {
                *top += min_dim.1;
                *right += min_dim.0;
            }
            if bl && !(br || tl) {
                *bottom += min_dim.1;
                *left += min_dim.0;
            }
            if br && !(bl || tr) {
                *bottom += min_dim.1;
                *right += min_dim.0;
            }
        }
        self.margin = overlaps;
    }

    fn open_tab_entity(
        &mut self,
        location: Location,
        activate: bool,
        selection_paths: Option<Vec<PathBuf>>,
        scrollable_id: widget::Id,
        window_id: Option<window::Id>,
        reopened_view: Option<ClosedTabView>,
        defer_load: bool,
    ) -> (Entity, Task<Message>) {
        let previous = self.tab_model.active();
        let mut config = self.config.tab;
        if reopened_view.is_some()
            && let Location::Search(_, _, show_hidden, _) = &location
        {
            config.show_hidden = *show_hidden;
        }
        let mut tab = Tab::new(
            location.clone(),
            config,
            self.config.thumb_cfg,
            Some(&self.state.sort_names),
            scrollable_id,
            window_id,
        );
        tab.mode = match self.mode {
            Mode::App => tab::Mode::App,
            Mode::Desktop => {
                tab.config.view = tab::View::Grid;
                tab::Mode::Desktop
            }
        };

        let entity = self
            .tab_model
            .insert()
            .text(tab.title())
            .data(tab)
            .closable();

        let entity = if activate {
            let entity = entity.activate().id();
            if let Some(panes) = self.split_panes.as_mut() {
                panes.activate(previous, entity);
            }
            entity
        } else {
            entity.id()
        };

        let mut tasks = Vec::with_capacity(4);
        if activate {
            tasks.push(task::widget(unfocus()));
        }
        tasks.push(self.update_title());
        if !defer_load {
            tasks.push(self.update_watcher());
            tasks.push(self.update_tab(entity, location, selection_paths));
        }
        if let Some(reopened_view) = reopened_view
            && let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
        {
            reopened_view.restore(tab);
        }
        (entity, Task::batch(tasks))
    }

    fn open_tab(
        &mut self,
        location: Location,
        activate: bool,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        self.open_tab_entity(
            location,
            activate,
            selection_paths,
            widget::Id::unique(),
            None,
            None,
            false,
        )
        .1
    }

    fn saved_search(&self, id: SavedSearchId) -> Option<&SavedSearch> {
        self.saved_searches.iter().find_map(|entry| match entry {
            SavedSearchEntry::Ready(search) if search.id == id => Some(search),
            _ => None,
        })
    }

    fn resolved_tab(&self, entity: Entity) -> Option<&Tab> {
        self.tab_model.data::<Tab>(entity).filter(|tab| {
            !self.pending_tab_locations.contains_key(&entity)
                && tab.storage_error.is_none()
                && !tab.has_unavailable_path_search()
        })
    }

    fn restore_workspace_snapshot(&mut self, snapshot: WorkspaceSnapshot) -> Task<Message> {
        if !matches!(self.mode, Mode::App) || !snapshot.supported() {
            return Task::none();
        }
        self.owns_workspace = true;
        let split = snapshot.split_pair();
        let mut split_entities = [None, None];
        let mut tasks = Vec::with_capacity(snapshot.tabs.len() + 2);
        let mut active = None;
        for (index, view) in snapshot.tabs.into_iter().enumerate() {
            let location = match &view.locator {
                WorkspaceLocator::Folder(root) => Location::Path(root.path().to_path_buf()),
                WorkspaceLocator::SavedSearch(_) | WorkspaceLocator::Recents => Location::Recents,
                WorkspaceLocator::Trash => Location::Trash,
            };
            let activate = index == snapshot.active;
            let (entity, task) = self.open_tab_entity(
                location,
                activate,
                None,
                widget::Id::unique(),
                None,
                Some(ClosedTabView {
                    view: view.view,
                    sort: view.sort,
                    search: None,
                }),
                true,
            );
            if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                tab.location_title = view.title.clone();
            }
            self.pending_tab_locations
                .insert(entity, PendingTabLocation::Workspace(view));
            if let Some([left, right]) = split {
                if index == left {
                    split_entities[0] = Some(entity);
                } else if index == right {
                    split_entities[1] = Some(entity);
                }
            }
            if activate {
                active = Some(entity);
            }
            tasks.push(task);
        }
        if let [Some(left), Some(right)] = split_entities {
            self.split_panes = Some(PanePair { left, right });
        }
        if let Some(entity) = active {
            tasks.push(self.resolve_pending_tab_location(entity));
        }
        tasks.push(self.update_title());
        Task::batch(tasks)
    }

    fn resolve_pending_tab_location(&mut self, entity: Entity) -> Task<Message> {
        let Some(pending) = self.pending_tab_locations.get(&entity).cloned() else {
            return Task::none();
        };
        let Some(tab) = self.tab_model.data_mut::<Tab>(entity) else {
            return Task::none();
        };
        if tab.storage_scans.is_pending() {
            return Task::none();
        }
        tab.storage_error = None;
        let location = tab.location.clone();
        let icon_sizes = tab.config.icon_sizes;
        let request = tab.storage_scans.start();
        let id = request.id();
        Task::future(async move {
            let result = request
                .run(&location, "startup-target", move || {
                    let mut search = None;
                    let mut selected_path = None;
                    let mut scanned = None;
                    let mut directory_identity = None;
                    let location = match pending {
                        PendingTabLocation::Workspace(tab) => match tab.locator {
                            WorkspaceLocator::Folder(root) => {
                                let location = Location::Path(root.revalidate()?);
                                let scan =
                                    location.scan_for_tab(icon_sizes).with_directory_identity();
                                if let Some(error) = scan.error {
                                    return Err(error.into());
                                }
                                let observed = scan.parent.as_ref().and_then(|parent| {
                                    SavedSearchRoot::from_metadata(
                                        root.path(),
                                        parent.metadata.path_entry_metadata()?,
                                    )
                                });
                                if observed.as_ref() != Some(&root) {
                                    return Err(io::ErrorKind::NotFound.into());
                                }
                                root.revalidate()?;
                                scanned = Some(scan);
                                location
                            }
                            WorkspaceLocator::SavedSearch(id) => {
                                let definition = SavedSearchStore::new()
                                    .and_then(|store| store.get(id))
                                    .map_err(io::Error::other)?;
                                let location = definition.location()?;
                                search = Some(definition);
                                location
                            }
                            WorkspaceLocator::Recents => Location::Recents,
                            WorkspaceLocator::Trash => Location::Trash,
                        },
                        PendingTabLocation::CommandLine(path) => {
                            let path = path.canonicalize()?;
                            if path.metadata()?.is_file()
                                && let Some(parent) = path.parent()
                            {
                                let location = Location::Path(parent.to_path_buf());
                                selected_path = Some(path);
                                location
                            } else {
                                Location::Path(path)
                            }
                        }
                        PendingTabLocation::Reopen(closed) => {
                            let location = closed.revalidate()?;
                            if !matches!(location, Location::Search(..)) {
                                let scan =
                                    location.scan_for_tab(icon_sizes).with_directory_identity();
                                if let Some(error) = scan.error {
                                    return Err(error.into());
                                }
                                if closed.directory_identity.is_some()
                                    && scan.directory_identity != closed.directory_identity
                                {
                                    return Err(io::ErrorKind::NotFound.into());
                                }
                                closed.revalidate()?;
                                scanned = Some(scan);
                            }
                            directory_identity = closed.directory_identity;
                            location
                        }
                    };
                    Ok::<_, io::Error>(ResolvedWorkspaceTab {
                        location,
                        search,
                        selected_path,
                        scanned,
                        directory_identity,
                    })
                })
                .await;
            match result {
                Some(result) => cosmic::action::app(Message::WorkspaceTabResolved(
                    entity,
                    id,
                    result.map_err(|error| error.kind()),
                )),
                None => cosmic::action::none(),
            }
        })
    }

    fn workspace_snapshot(&self) -> Option<WorkspaceSnapshot> {
        let active = self.tab_model.active();
        let mut active_index = 0;
        let mut split = [None, None];
        let mut tabs = Vec::new();
        for entity in self.tab_model.iter() {
            let Some(tab) = self.tab_model.data::<Tab>(entity) else {
                continue;
            };
            let locator = if let Some(PendingTabLocation::Workspace(pending)) =
                self.pending_tab_locations.get(&entity)
            {
                pending.locator.clone()
            } else {
                match &tab.location {
                    Location::Path(path) => {
                        let Some(ItemMetadata::Path { metadata, .. }) =
                            tab.parent_item_opt.as_ref().map(|parent| &parent.metadata)
                        else {
                            continue;
                        };
                        let Some(root) = SavedSearchRoot::from_metadata(path, metadata) else {
                            continue;
                        };
                        WorkspaceLocator::Folder(root)
                    }
                    Location::Search(..) => {
                        let Some(id) = tab.saved_search_id else {
                            continue;
                        };
                        WorkspaceLocator::SavedSearch(id)
                    }
                    Location::Recents => WorkspaceLocator::Recents,
                    Location::Trash => WorkspaceLocator::Trash,
                    _ => continue,
                }
            };
            if entity == active {
                active_index = tabs.len();
            }
            if let Some(panes) = self.split_panes {
                if entity == panes.left {
                    split[0] = Some(tabs.len());
                } else if entity == panes.right {
                    split[1] = Some(tabs.len());
                }
            }
            tabs.push(WorkspaceTab {
                locator,
                title: tab.title(),
                view: tab.config.view,
                sort: (tab.sort_name, tab.sort_direction),
            });
            if tabs.len() == MAX_WORKSPACE_TABS {
                break;
            }
        }
        let mut snapshot = WorkspaceSnapshot::new(tabs, active_index)?;
        if let [Some(left), Some(right)] = split {
            snapshot.split = Some([left, right]);
        }
        Some(snapshot)
    }

    fn pane_contents(&self, entity: Entity, width: Option<f32>) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();
        let app_mode = matches!(self.mode, Mode::App);
        let mut tab_column = widget::column::with_capacity(4);
        if let Some(tab) = self.tab_model.data::<Tab>(entity) {
            if let Some(filter) = tab.folder_filter_view() {
                tab_column = tab_column
                    .push(filter.map(move |message| Message::TabMessage(Some(entity), message)));
            }
            let save = (app_mode
                && matches!(&tab.location, Location::Search(SearchLocation::Path(_), query, ..)
                    if !query.trim().is_empty()))
            .then(|| {
                widget::button::text(fl!("save-search"))
                    .padding([space_xxs, space_xxs])
                    .on_press(Message::SaveSearch(entity))
                    .into()
            });
            if let Some(search) = tab.search_controls(
                width,
                move |message| Message::TabMessage(Some(entity), message),
                save,
            ) {
                tab_column = tab_column.push(search);
            }
            if app_mode && tab.storage_error.is_some() {
                let location = match &tab.location {
                    Location::Network(uri, name, _) => url::Url::parse(uri).map_or_else(
                        |_| name.clone(),
                        |mut url| {
                            let _ = url.set_password(None);
                            let _ = url.set_username("");
                            url.set_query(None);
                            url.set_fragment(None);
                            url.into()
                        },
                    ),
                    location => location
                        .path_opt()
                        .map_or_else(|| tab.title(), |path| path.display().to_string()),
                };
                tab_column = tab_column.push(
                    widget::column::with_capacity(2)
                        .push(widget::text::body(fl!(
                            "tab-location-unavailable",
                            location = location
                        )))
                        .push(
                            widget::row::with_capacity(2)
                                .push(widget::button::standard(fl!("try-again")).on_press(
                                    Message::TabMessage(Some(entity), tab::Message::Reload),
                                ))
                                .push(
                                    widget::button::text(fl!("close-tab"))
                                        .on_press(Message::TabDiscard(entity)),
                                )
                                .spacing(space_xxs),
                        )
                        .padding(space_s)
                        .spacing(space_s),
                );
            } else {
                let tab_view = tab
                    .view(
                        &self.key_binds,
                        &self.modifiers,
                        self.clipboard_has_content(),
                        &self.config.context_actions,
                    )
                    .map(move |message| Message::TabMessage(Some(entity), message));
                tab_column = tab_column.push(tab_view);
                if app_mode
                    && tab.search_status().is_some()
                    && tab.selected_local_parent().is_some()
                {
                    tab_column = tab_column.push(
                        widget::container(
                            widget::button::text(fl!("open-containing-folder"))
                                .padding([space_xxs, space_xxs])
                                .on_press(Message::OpenContainingFolder(entity)),
                        )
                        .padding([0, space_s]),
                    );
                }
            }
        }

        tab_column.into()
    }

    fn split_content(&self, panes: PanePair) -> Element<'_, Message> {
        let active = self.tab_model.active();
        let view = move |size: Size| -> Element<'_, Message> {
            let wide = size.width >= MIN_SPLIT_CONTENT_WIDTH;
            self.split_views_visible.set(wide);
            if !wide {
                return self.pane_contents(active, Some(size.width));
            }

            let pane = |entity| -> Element<'_, Message> {
                let width = (size.width - 1.0 - 2.0 * f32::from(theme::spacing().space_xxs)) / 2.0;
                let contents = self.pane_contents(entity, Some(width));
                let selectable = if active == entity {
                    contents
                } else {
                    crate::mouse_area::MouseArea::new(contents)
                        .on_pointer_press(Message::PanePointerActivate(entity))
                        .into()
                };
                widget::container(selectable)
                    .width(Length::FillPortion(1))
                    .height(Length::Fill)
                    .into()
            };
            widget::row::with_children([
                pane(panes.left),
                cosmic::iced::widget::rule::vertical(1).into(),
                pane(panes.right),
            ])
            .height(Length::Fill)
            .spacing(theme::spacing().space_xxs)
            .into()
        };

        #[cfg(feature = "a11y")]
        return crate::accessible_responsive::responsive(view);
        #[cfg(not(feature = "a11y"))]
        widget::responsive(view).into()
    }

    fn close_main_window(&mut self, window_id: WindowId) -> Task<Message> {
        self.core.set_main_window_id(None);
        Task::batch([
            window::close(window_id),
            Task::done(cosmic::action::app(Message::MaybeExit)),
        ])
    }

    fn open_saved_search(&mut self, id: SavedSearchId) -> Task<Message> {
        if !matches!(self.mode, Mode::App) {
            return Task::none();
        }
        let Some(search) = self.saved_search(id).cloned() else {
            return Task::none();
        };
        Task::future(async move {
            let definition = search.clone();
            let result = tokio::task::spawn_blocking(move || definition.location())
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(|error| error.to_string()));
            cosmic::action::app(Message::SavedSearchOpened(search, result))
        })
    }

    fn open_file_pin(favorite: Favorite) -> Task<Message> {
        let Favorite::PinnedFile {
            path,
            identity: Some(identity),
            ..
        } = &favorite
        else {
            return Task::none();
        };
        let path = PathBuf::from(path);
        let identity = identity.clone();
        Task::future(async move {
            let result = tokio::task::spawn_blocking(move || identity.revalidate(&path))
                .await
                .map_err(|_| io::ErrorKind::Other)
                .and_then(|result| result.map_err(|error| error.kind()));
            cosmic::action::app(Message::FilePinOpened(favorite, result))
        })
    }

    fn select_file_for_pin(&mut self, favorite: Favorite) -> Task<Message> {
        let Some(path) = favorite.path_opt() else {
            return Task::none();
        };
        self.path_selection_dialog(
            &[path],
            DialogKind::OpenFile,
            move |id, result| Message::FilePinReselected(id, favorite.clone(), result),
            fl!("file-pin-reselect"),
            fl!("file-pin-choose"),
        )
    }

    fn saved_search_error(&mut self, text: String, id: Option<SavedSearchId>) -> Task<Message> {
        let mut toast = widget::toaster::Toast::new(text);
        if let Some(id) = id {
            toast = toast.action(fl!("edit-saved-search"), move |_| {
                Message::NavMenuAction(NavMenuAction::EditSavedSearch(id))
            });
        }
        self.toasts.push(toast).map(cosmic::Action::App)
    }

    fn save_search_changes(
        change: impl FnOnce() -> anyhow::Result<Vec<SavedSearchEntry>> + Send + 'static,
    ) -> Task<Message> {
        Task::future(async move {
            let result = tokio::task::spawn_blocking(change)
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(|error| error.to_string()));
            cosmic::action::app(Message::SavedSearchSaved(result))
        })
    }

    fn close_tab(&mut self, entity: Entity, remember: bool) -> Task<Message> {
        let Some(tab) = self.tab_model.data::<Tab>(entity) else {
            return Task::none();
        };
        let last_tab = self.tab_model.len() == 1;
        if last_tab && matches!(self.mode, Mode::App) {
            return self.update(Message::WindowClose);
        }
        if remember
            && matches!(self.mode, Mode::App)
            && !last_tab
            && !self.pending_tab_locations.contains_key(&entity)
        {
            let saved_root = tab
                .saved_search_id
                .and_then(|id| self.saved_search(id))
                .map(|search| search.root.clone());
            if let Some(closed_tab) = ClosedTab::from_tab(tab, saved_root) {
                self.closed_tabs.push(closed_tab);
            }
        }

        let other_pane = self.split_panes.and_then(|panes| panes.other(entity));
        if other_pane.is_some() {
            self.split_panes = None;
            self.split_views_visible.set(false);
        }
        let mut tasks = Vec::with_capacity(2);
        if last_tab {
            tasks.push(Task::done(cosmic::action::app(Message::WindowClose)));
        } else if entity == self.tab_model.active()
            && let Some(position) = self.tab_model.position(entity)
        {
            let adjacent = if position > 0 {
                position - 1
            } else {
                position + 1
            };
            if let Some(next) = other_pane.or_else(|| self.tab_model.entity_at(adjacent)) {
                tasks.push(self.update(Message::TabActivate(next)));
            }
        }

        self.tab_model.remove(entity);
        self.pending_tab_locations.remove(&entity);
        self.update_tab_labels();
        tasks.push(self.update_watcher());
        Task::batch(tasks)
    }

    fn delete(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Task<Message> {
        self.operation(Operation::Delete {
            paths: paths.into_iter().collect(),
        })
    }

    fn selected_source_guards(&self, entity: Entity, paths: &[PathBuf]) -> Vec<SourceGuard> {
        let Some(tab) = self.tab_model.data::<Tab>(entity) else {
            return Vec::new();
        };
        if !matches!(tab.location, Location::Search(..)) {
            return Vec::new();
        }
        Self::path_source_guards(tab, paths)
    }

    fn path_source_guards(tab: &Tab, paths: &[PathBuf]) -> Vec<SourceGuard> {
        let paths: FxHashSet<_> = paths.iter().collect();
        tab.items_opt()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let path = item.path_opt()?;
                if !paths.contains(path) {
                    return None;
                }
                let metadata = item.metadata.path_entry_metadata()?;
                Some(SourceGuard::new(path.clone(), metadata))
            })
            .collect()
    }

    fn confirm_pane_transfer(
        &mut self,
        source: Entity,
        destination: Entity,
        move_files: bool,
    ) -> Task<Message> {
        if source == destination {
            return Task::none();
        }
        let Some(source_tab) = self.tab_model.data::<Tab>(source) else {
            return Task::none();
        };
        let Some((destination, destination_guard)) =
            self.resolved_tab(destination).and_then(|tab| {
                let Location::Path(path) = &tab.location else {
                    return None;
                };
                if tab.items_opt().is_none() {
                    return None;
                }
                let ItemMetadata::Path { metadata, .. } = &tab.parent_item_opt.as_ref()?.metadata
                else {
                    return None;
                };
                if !metadata.is_dir() || FsKind::new(metadata) != FsKind::Local {
                    return None;
                }
                // A final slash can cause symlink_metadata to follow a
                // replacement symlink. Guard the directory entry itself.
                let path = path.components().collect::<PathBuf>();
                let guard = SourceGuard::new(path.clone(), metadata);
                Some((path, guard))
            })
        else {
            return self.push_dialog(
                DialogPage::TransferError(fl!("pane-destination-unavailable")),
                None,
            );
        };
        let paths = self.selected_paths(Some(source)).collect::<Vec<_>>();
        if paths.is_empty() {
            return Task::none();
        }
        let mut guards = Self::path_source_guards(source_tab, &paths);
        if guards.len() != paths.len() {
            return self.push_dialog(
                DialogPage::TransferError(fl!("pane-source-unavailable")),
                None,
            );
        }
        guards.push(destination_guard);
        let source = if paths.len() == 1 {
            paths[0].display().to_string()
        } else {
            source_tab.location.to_string()
        };
        self.push_dialog(
            DialogPage::PaneTransfer {
                paths,
                guards,
                source,
                destination,
                move_files,
            },
            Some(PANE_TRANSFER_BUTTON_ID.clone()),
        )
    }

    fn operation(&mut self, operation: Operation) -> Task<Message> {
        self.operation_guarded(operation, Vec::new(), None)
    }

    fn operation_guarded(
        &mut self,
        operation: Operation,
        guards: Vec<SourceGuard>,
        local_destination: Option<PathBuf>,
    ) -> Task<Message> {
        let id = self.pending_operation_id;
        let controller = Controller::for_operation(id);
        let compio_tx = self.compio_tx.clone();

        self.pending_operation_id += 1;
        if operation.show_progress_notification() {
            self.progress_operations.insert(id);
        }
        self.pending_operations
            .insert(id, (operation.clone(), controller.clone()));

        // Use a task to send operations to the compio runtime thread.
        cosmic::Task::stream(cosmic::iced::stream::channel(4, move |msg_tx| async move {
            let (tx, rx) = tokio::sync::oneshot::channel();

            let msg_tx = Arc::new(tokio::sync::Mutex::new(msg_tx));

            let msg_tx_clone = msg_tx.clone();

            _ = compio_tx
                .send(Box::pin(async move {
                    let result = async {
                        if !guards.is_empty() || local_destination.is_some() {
                            let validation = compio::runtime::spawn_blocking(move || {
                                for guard in guards {
                                    guard.verify()?;
                                }
                                if let Some(destination) = local_destination {
                                    let metadata = fs::metadata(&destination).map_err(|error| {
                                        format!("{}: {}", destination.display(), error)
                                    })?;
                                    if !metadata.is_dir() || FsKind::new(&metadata) != FsKind::Local
                                    {
                                        return Err(format!(
                                            "{}: {}",
                                            destination.display(),
                                            fl!("pane-destination-unavailable")
                                        ));
                                    }
                                }
                                Ok(())
                            })
                            .await
                            .map_err(|error| {
                                OperationError::from_err(
                                    format!("operation validation failed: {error:?}"),
                                    &controller,
                                )
                            })?;
                            validation
                                .map_err(|error| OperationError::from_err(error, &controller))?;
                        }
                        operation.perform(&msg_tx_clone, controller).await
                    }
                    .await;
                    let msg = match result {
                        Ok(result_paths) => Message::PendingComplete(id, result_paths),
                        Err(err) => Message::PendingError(id, err),
                    };

                    _ = tx.send(msg);
                }))
                .await;

            if let Ok(msg) = rx.await {
                let _ = msg_tx.lock().await.send(msg).await;
            }
        }))
        .map(cosmic::Action::App)
    }

    /// Will join operations together into a single task that will return a single
    /// Message::PendingResults message when all operations are complete.
    fn join_operations(&mut self, operations: Vec<Operation>) -> Task<Message> {
        Task::batch(
            operations
                .into_iter()
                .map(|operation| self.operation(operation)),
        )
        .collect()
        .map(|messages| {
            let results = messages.into_iter().fold(
                Message::PendingResults(Vec::new(), Vec::new()),
                |mut acc, message| {
                    if let Message::PendingResults(completed, errors) = &mut acc {
                        match message {
                            cosmic::Action::App(Message::PendingComplete(id, selection)) => {
                                completed.push((id, selection));
                            }
                            cosmic::Action::App(Message::PendingError(id, err)) => {
                                errors.push((id, err));
                            }
                            _ => {}
                        }
                    }
                    acc
                },
            );
            cosmic::Action::App(results)
        })
    }

    fn refresh_affected_searches(
        &mut self,
        changed_paths: &FxHashSet<PathBuf>,
        trashed: bool,
    ) -> Task<Message> {
        if changed_paths.is_empty() && !trashed {
            return Task::none();
        }
        let searches: Vec<_> = self
            .tab_model
            .iter()
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                let Location::Search(scope, ..) = &tab.location else {
                    return None;
                };
                let affected = match scope {
                    SearchLocation::Path(root) => changed_paths
                        .iter()
                        .any(|path| path.starts_with(root) || root.starts_with(path)),
                    SearchLocation::Trash => trashed,
                    SearchLocation::Recents => !changed_paths.is_empty(),
                };
                affected.then(|| (entity, tab.location.clone()))
            })
            .collect();
        Task::batch(
            searches
                .into_iter()
                .map(|(entity, location)| self.update_tab(entity, location, None)),
        )
    }

    fn handle_completed_operations(
        &mut self,
        completed: Vec<(u64, OperationSelection)>,
    ) -> Task<Message> {
        let mut commands = Vec::with_capacity(4 * completed.len());
        let mut op_sel = OperationSelection::default();
        let mut updated_paths = FxHashSet::default();
        let mut updated_trash = false;
        for (id, op_sel_pending) in completed {
            if let Some((op, controller)) = self.pending_operations.remove(&id) {
                let cancelled = controller.is_cancelled();
                #[cfg(feature = "a11y")]
                commands.push(if cancelled {
                    self.operation_announcement
                        .queue(OperationOutcome::Cancelled, || {
                            fl!("operation-announcement-cancelled")
                        })
                } else {
                    self.operation_announcement
                        .queue(OperationOutcome::Completed, || match &op {
                            Operation::Copy { .. } | Operation::Move { .. } => {
                                fl!("operation-announcement-finished")
                            }
                            _ => op.completed_text(),
                        })
                });
                match &op {
                    Operation::Delete { paths } => {
                        updated_paths.extend(paths.iter().cloned());
                        updated_trash = true;
                    }
                    Operation::PermanentlyDelete { paths } => {
                        updated_paths.extend(paths.iter().cloned())
                    }
                    Operation::Move { paths, to, .. } => {
                        updated_paths.extend(paths.iter().cloned());
                        updated_paths.insert(to.clone());
                    }
                    Operation::Copy { to, .. } => {
                        updated_paths.insert(to.clone());
                    }
                    Operation::Rename { from, to } => {
                        updated_paths.extend([from.clone(), to.clone()])
                    }
                    Operation::DeleteTrash { .. }
                    | Operation::EmptyTrash
                    | Operation::Restore { .. } => {
                        updated_trash = true;
                    }
                    _ => {}
                }
                // Show toast for some operations
                if !cancelled && let Some(description) = op.toast() {
                    if let Operation::Delete { ref paths } = op {
                        let paths: Arc<[PathBuf]> = Arc::from(paths.as_slice());
                        commands.push(
                            self.toasts
                                .push(
                                    widget::toaster::Toast::new(description)
                                        .action(fl!("undo"), move |tid| {
                                            Message::UndoTrash(tid, paths.clone())
                                        }),
                                )
                                .map(cosmic::Action::App),
                        );
                    } else {
                        commands.push(
                            self.toasts
                                .push(widget::toaster::Toast::new(description))
                                .map(cosmic::Action::App),
                        );
                    }
                }

                // If a favorite for a path has been renamed or moved, update it.
                if !cancelled && let Operation::Rename { ref from, ref to } = op {
                    commands.push(self.update_favorites(&[(from, to)]));
                } else {
                    commands.push(self.update_favorites(&op_sel_pending.moved));
                }

                if matches!(op, Operation::RemoveFromRecents { .. }) {
                    commands.push(self.rescan_recents());
                }

                if !cancelled {
                    self.complete_operations.insert(id, op);
                } else {
                    self.progress_operations.remove(&id);
                    self.record_cancelled_transfer(id, op, &op_sel_pending.selected);
                    commands.push(
                        self.toasts
                            .push(widget::toaster::Toast::new(fl!("cancelled")))
                            .map(cosmic::Action::App),
                    );
                }
            }
            op_sel.ignored.extend(op_sel_pending.ignored);
            op_sel.selected.extend(op_sel_pending.selected);
        }
        // Close progress notification if all relevant operations are finished
        if !self
            .pending_operations
            .values()
            .any(|(op, _)| op.show_progress_notification())
        {
            self.progress_operations.clear();
        }
        // Potentially show a notification
        commands.push(self.update_notification());
        // Rescan and select based on operation
        let active_has_search = self
            .tab_model
            .active_data::<Tab>()
            .is_some_and(|tab| matches!(tab.location, Location::Search(..)));
        if !active_has_search {
            commands.push(self.rescan_operation_selection(op_sel));
        }
        commands.push(self.refresh_affected_searches(&updated_paths, updated_trash));

        Task::batch(commands)
    }

    fn record_cancelled_transfer(&mut self, id: u64, op: Operation, placed: &[PathBuf]) {
        if matches!(op, Operation::Copy { .. } | Operation::Move { .. }) {
            self.cancelled_transfers.insert(
                id,
                (op, placed.len(), placed.iter().take(3).cloned().collect()),
            );
        }
    }

    fn handle_operation_errors(&mut self, errors: Vec<(u64, OperationError)>) -> Task<Message> {
        let mut tasks = Vec::new();
        let mut failed = Vec::new();
        let mut updated_paths = FxHashSet::default();
        let mut updated_trash = false;
        let mut op_sel = OperationSelection::default();
        for (id, err) in errors.into_iter() {
            if !err.selection.selected.is_empty() {
                updated_paths.extend(err.selection.selected.iter().cloned());
                op_sel.ignored.extend(err.selection.ignored.iter().cloned());
                op_sel
                    .selected
                    .extend(err.selection.selected.iter().cloned());
            }
            for (from, to) in &err.selection.moved {
                updated_paths.extend([from.clone(), to.clone()]);
            }
            tasks.push(self.update_favorites(&err.selection.moved));
            if !err.trashed.is_empty() {
                updated_paths.extend(err.trashed.iter().cloned());
                updated_trash = true;
                let paths: Arc<[PathBuf]> = Arc::from(err.trashed.as_slice());
                let description = Operation::Delete {
                    paths: err.trashed.clone(),
                }
                .completed_text();
                tasks.push(
                    self.toasts
                        .push(
                            widget::toaster::Toast::new(description)
                                .action(fl!("undo"), move |tid| {
                                    Message::UndoTrash(tid, paths.clone())
                                }),
                        )
                        .map(cosmic::Action::App),
                );
            }
            if let Some((op, controller)) = self.pending_operations.remove(&id) {
                self.progress_operations.remove(&id);
                if controller.is_cancelled() {
                    self.record_cancelled_transfer(id, op, &err.selection.selected);
                    #[cfg(feature = "a11y")]
                    tasks.push(
                        self.operation_announcement
                            .queue(OperationOutcome::Cancelled, || {
                                fl!("operation-announcement-cancelled")
                            }),
                    );
                    tasks.push(
                        self.toasts
                            .push(widget::toaster::Toast::new(fl!("cancelled")))
                            .map(cosmic::Action::App),
                    );
                    continue;
                }
                match err.kind {
                    OperationErrorType::Generic(_) => {
                        failed.push(id);
                        #[cfg(feature = "a11y")]
                        tasks.push(
                            self.operation_announcement
                                .queue(OperationOutcome::Failed, || {
                                    fl!("operation-announcement-failed")
                                }),
                        );
                    }
                    OperationErrorType::PasswordRequired => {
                        tasks.push(self.dialog_pages.push_back(DialogPage::ExtractPassword {
                            id,
                            password: String::new(),
                        }));
                    }
                }

                self.failed_operations
                    .insert(id, (op, controller, err.to_string()));
            }
        }
        if !failed.is_empty() {
            tasks.push(
                self.dialog_pages
                    .push_back(DialogPage::FailedOperations(failed)),
            );
            tasks.push(widget::text_input::focus(self.dialog_text_input.clone()));
        }

        // Close progress notification if all relevant operations are finished
        if !self
            .pending_operations
            .values()
            .any(|(op, _)| op.show_progress_notification())
        {
            self.progress_operations.clear();
        }
        tasks.push(self.update_notification());
        if !op_sel.selected.is_empty()
            && self
                .tab_model
                .active_data::<Tab>()
                .is_some_and(|tab| !matches!(tab.location, Location::Search(..)))
        {
            tasks.push(self.rescan_operation_selection(op_sel));
        }
        if !updated_paths.is_empty() {
            tasks.push(self.refresh_affected_searches(&updated_paths, updated_trash));
        }
        Task::batch(tasks)
    }

    fn remove_window(&mut self, id: &window::Id) {
        if let Some(window) = self.windows.remove(id)
            && let WindowKind::Desktop(entity) = window.kind
        {
            // Remove the tab from the tab model
            self.tab_model.remove(entity);
        }
    }

    fn rescan_operation_selection(&mut self, op_sel: OperationSelection) -> Task<Message> {
        log::info!("rescan_operation_selection {op_sel:?}");
        let entity = self.tab_model.active();
        let Some(tab) = self.tab_model.data::<Tab>(entity) else {
            return Task::none();
        };
        let Some(items) = tab.items_opt() else {
            return Task::none();
        };
        for item in items {
            if item.state.selected {
                if let Some(path) = item.path_opt()
                    && (op_sel.selected.contains(path) || op_sel.ignored.contains(path))
                {
                    // Ignore if path in selected or ignored paths
                    continue;
                }

                // Return if there is a previous selection not matching
                return Task::none();
            }
        }
        self.update_tab(entity, tab.location.clone(), Some(op_sel.selected))
    }

    fn update_tab(
        &mut self,
        entity: Entity,
        location: Location,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        if let Location::Search(_, term, ..) = location {
            self.search_set(entity, Some(term), selection_paths)
        } else {
            self.rescan_tab(entity, location, selection_paths)
        }
    }

    fn rescan_tab(
        &mut self,
        entity: Entity,
        location: Location,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        if self.pending_tab_locations.contains_key(&entity) {
            return Task::none();
        }
        let active = self.tab_model.active() == entity;
        let Some(tab) = self.tab_model.data_mut::<Tab>(entity) else {
            return Task::none();
        };
        if matches!(tab.location, Location::Search(..)) || location.normalize_uri() != tab.location
        {
            return Task::none();
        }
        let location = tab.location.clone();
        let request = tab.storage_scans.start();
        let id = request.id();
        let icon_sizes = tab.config.icon_sizes;
        #[cfg(feature = "gvfs")]
        let mounter_items = self.mounter_items.clone();

        Task::future(async move {
            let scan_location = location.clone();
            let scan = move || {
                scan_location
                    .scan_for_tab(icon_sizes)
                    .with_directory_identity()
            };
            let scanned = if active {
                request.run(&location, "directory-scan", scan).await
            } else {
                request
                    .run_background(&location, "directory-scan", scan)
                    .await
            };
            let Some(mut scanned) = scanned else {
                return cosmic::action::none();
            };
            #[cfg(feature = "gvfs")]
            {
                let mounter_paths: Box<[_]> = mounter_items
                    .values()
                    .flatten()
                    .filter_map(MounterItem::path)
                    .collect();
                if !mounter_paths.is_empty() {
                    for item in &mut scanned.items {
                        item.is_mount_point =
                            item.path_opt().is_some_and(|p| mounter_paths.contains(p));
                    }
                }
            }
            cosmic::action::app(Message::TabRescan(
                entity,
                id,
                location,
                scanned,
                selection_paths,
            ))
        })
    }

    fn rescan_trash(&mut self) -> Task<Message> {
        let needs_reload: Box<[_]> = self
            .tab_model
            .iter()
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                tab.location
                    .is_trash()
                    .then_some((entity, tab.location.clone()))
            })
            .collect();

        let commands = needs_reload
            .into_iter()
            .map(|(entity, location)| self.update_tab(entity, location, None));

        Task::batch(commands)
    }

    fn rescan_recents(&mut self) -> Task<Message> {
        let needs_reload: Box<[_]> = self
            .tab_model
            .iter()
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                tab.location
                    .is_recents()
                    .then_some((entity, tab.location.clone()))
            })
            .collect();

        let commands = needs_reload
            .into_iter()
            .map(|(entity, location)| self.update_tab(entity, location, None));

        Task::batch(commands)
    }

    fn search_get(&self) -> Option<&str> {
        let entity = self.tab_model.active();
        let tab = self.tab_model.data::<Tab>(entity)?;
        match &tab.location {
            Location::Search(_, term, ..) => Some(term),
            _ => None,
        }
    }

    fn search_set_active(&mut self, term_opt: Option<String>) -> Task<Message> {
        let entity = self.tab_model.active();
        self.search_set(entity, term_opt, None)
    }

    fn search_set(
        &mut self,
        tab: Entity,
        term_opt: Option<String>,
        mut selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        if self.pending_tab_locations.contains_key(&tab) {
            return Task::none();
        }
        let mut title_location_opt = None;
        if let Some(tab) = self.tab_model.data_mut::<Tab>(tab) {
            let is_search = tab.search_status().is_some();
            match term_opt {
                Some(term) => {
                    let Some(scope) = tab.location.search_scope() else {
                        return Task::none();
                    };
                    tab.remember_search_origin(None);
                    let location =
                        Location::Search(scope, term, tab.config.show_hidden, Instant::now());
                    tab.change_location(&location, None);
                    if let Some(paths) = selection_paths.take() {
                        tab.restore_search_selection(paths);
                    }
                    title_location_opt = Some((tab.title(), tab.location.clone(), !is_search));
                }
                None => {
                    let Some(selected) = tab.leave_search() else {
                        return Task::none();
                    };
                    if selection_paths.is_none() && !selected.is_empty() {
                        selection_paths = Some(selected);
                    }
                    title_location_opt = Some((tab.title(), tab.location.clone(), false));
                }
            }
        }
        if let Some((title, location, focus_search)) = title_location_opt {
            self.tab_model.text_set(tab, title);
            let focus_search = focus_search && tab == self.tab_model.active();
            if tab == self.tab_model.active() {
                if focus_search {
                    self.search_focused = true;
                    self.search_composing = false;
                } else if !matches!(location, Location::Search(..)) {
                    self.search_focused = false;
                    self.search_composing = false;
                }
            }
            return Task::batch([
                self.update_title(),
                self.update_watcher(),
                self.rescan_tab(tab, location, selection_paths),
                if focus_search {
                    widget::text_input::focus(self.search_id.clone())
                } else {
                    Task::none()
                },
            ]);
        }
        Task::none()
    }

    fn selected_paths(
        &self,
        entity_opt: Option<Entity>,
    ) -> impl Iterator<Item = PathBuf> + use<'_> {
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        self.tab_model
            .data::<Tab>(entity)
            .into_iter()
            .flat_map(|tab| {
                tab.selected_locations()
                    .into_iter()
                    .filter_map(Location::into_path_opt)
            })
    }

    fn open_selected_directories(
        &mut self,
        entity_opt: Option<Entity>,
        window: bool,
    ) -> Task<Message> {
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        let Some(tab) = self.tab_model.data::<Tab>(entity) else {
            return Task::none();
        };
        let selected: Vec<_> = tab
            .selected_items()
            .filter_map(|item| Some((item.path_opt()?.clone(), item.metadata.directory_hint())))
            .collect();
        if selected.iter().all(|(_, hint)| hint.is_some()) {
            return self.open_directory_paths(
                selected
                    .into_iter()
                    .filter_map(|(path, hint)| (hint == Some(true)).then_some(path)),
                window,
            );
        }
        let location = tab.location.clone();
        Task::perform(
            async move {
                let mut requests = StorageRequests::default();
                let mut directories = Vec::new();
                for (path, hint) in selected {
                    let is_directory = if let Some(is_directory) = hint {
                        is_directory
                    } else {
                        let target = Location::Path(path.clone());
                        let probe = path.clone();
                        requests
                            .start()
                            .run(&target, "open-directory-kind", move || probe.is_dir())
                            .await
                            == Some(true)
                    };
                    if is_directory {
                        directories.push(path);
                    }
                }
                (location, directories)
            },
            move |(location, directories)| {
                cosmic::action::app(Message::OpenSelectedDirectories(
                    entity,
                    location,
                    directories,
                    window,
                ))
            },
        )
    }

    fn open_directory_paths(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        window: bool,
    ) -> Task<Message> {
        if !window {
            return Task::batch(
                paths
                    .into_iter()
                    .map(|path| self.open_tab(Location::Path(path), false, None)),
            );
        }
        match env::current_exe() {
            Ok(exe) => paths.into_iter().for_each(|path| {
                if let Err(err) = process::Command::new(&exe).arg(path).spawn() {
                    log::error!("failed to execute {}: {}", exe.display(), err);
                }
            }),
            Err(err) => log::error!("failed to get current executable path: {err}"),
        }
        Task::none()
    }

    fn set_cut(&mut self, entity_opt: Option<Entity>) {
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
            tab.cut_selected();
        }
    }

    fn update_config(&mut self) -> Task<Message> {
        let sidebar = self.refresh_sidebar(false);
        let trash_icon = self.refresh_trash_icon();
        // Tabs are collected first to placate the borrowck
        let tabs: Box<[_]> = self.tab_model.iter().collect();
        // Update main conf and each tab with the new config
        let commands = std::iter::once(cosmic::command::set_theme(self.config.app_theme.theme()))
            .chain(tabs.into_iter().map(|entity| {
                self.update(Message::TabMessage(
                    Some(entity),
                    tab::Message::Config(self.config.tab),
                ))
            }));
        Task::batch(commands.chain([sidebar, trash_icon]))
    }

    fn update_desktop(&mut self) -> Task<Message> {
        let needs_reload: Box<[_]> = (self.tab_model.iter())
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                if let Location::Desktop(path, output, _) = &tab.location {
                    Some((
                        entity,
                        Location::Desktop(path.clone(), output.clone(), self.config.desktop),
                    ))
                } else {
                    None
                }
            })
            .collect();

        let mut commands = Vec::with_capacity(needs_reload.len());
        for (entity, location) in needs_reload {
            if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                tab.location = location.clone();
            }
            commands.push(self.update_tab(entity, location, None));
        }
        Task::batch(commands)
    }

    fn activate_nav_model_location(&mut self, location: &Location) {
        let saved_search_id = self
            .tab_model
            .active_data::<Tab>()
            .filter(|tab| &tab.location == location)
            .and_then(|tab| tab.saved_search_id);
        let nav_bar_id = self.nav_model.iter().find(|&id| {
            if let Some(saved_search_id) = saved_search_id {
                self.nav_model.data::<SavedSearchId>(id) == Some(&saved_search_id)
            } else {
                self.nav_model
                    .data::<Location>(id)
                    .is_some_and(|l| l == location)
            }
        });

        if let Some(id) = nav_bar_id {
            self.nav_model.activate(id);
        } else {
            let active = self.nav_model.active();
            segmented_button::Selectable::deactivate(&mut self.nav_model, active);
        }
    }

    fn refresh_sidebar(&mut self, refresh: bool) -> Task<Message> {
        self.update_nav_model();
        let paths = self
            .config
            .favorites
            .iter()
            .filter(|favorite| {
                !matches!(
                    favorite,
                    Favorite::PinnedFile {
                        identity: Some(_),
                        ..
                    }
                )
            })
            .filter_map(|favorite| favorite.path_opt());
        let requests = self.sidebar_storage.update(paths, refresh);
        Task::batch(requests.into_iter().map(|(path, request)| {
            Task::future(async move {
                let id = request.id();
                let location = Location::Path(path.clone());
                let probe = path.clone();
                match request
                    .run_background(&location, "sidebar", move || probe.is_dir())
                    .await
                {
                    Some(is_dir) => cosmic::action::app(Message::FavoriteType(path, id, is_dir)),
                    None => cosmic::action::none(),
                }
            })
        }))
    }

    fn refresh_trash_icon(&mut self) -> Task<Message> {
        let request = self.trash_icon_requests.start();
        Task::future(async move {
            let id = request.id();
            match request
                .run_background(&Location::Trash, "trash-icon", Trash::is_empty)
                .await
            {
                Some(empty) => cosmic::action::app(Message::TrashIcon(id, empty)),
                None => cosmic::action::none(),
            }
        })
    }

    fn update_nav_model(&mut self) {
        let mut nav_model = segmented_button::ModelBuilder::default();

        if self.config.show_recents {
            nav_model = nav_model.insert(|b| {
                b.text(fl!("recents"))
                    .icon(icon::from_name("document-open-recent-symbolic"))
                    .data(Location::Recents)
            });
        }

        for favorite in &self.config.favorites {
            if let Some(path) = favorite.path_opt() {
                let name = favorite.display_name().unwrap_or_else(|| fl!("filesystem"));
                let guarded = matches!(
                    favorite,
                    Favorite::PinnedFile {
                        identity: Some(_),
                        ..
                    }
                );
                let is_directory = !guarded && self.sidebar_storage.is_directory(&path);
                nav_model = nav_model.insert(move |b| {
                    let b = b
                        .text(name.clone())
                        .icon(
                            icon::icon(if is_directory {
                                folder_icon_symbolic(&path, 16)
                            } else {
                                icon::from_name("text-x-generic-symbolic").size(16).handle()
                            })
                            .size(16),
                        )
                        .data(favorite.clone());
                    if guarded {
                        b
                    } else {
                        b.data(match favorite {
                            Favorite::Network { uri, name, path } => {
                                Location::Network(uri.clone(), name.clone(), Some(path.to_owned()))
                            }
                            _ => Location::Path(path.clone()),
                        })
                    }
                });
            }
        }

        for (i, entry) in self.saved_searches.iter().enumerate() {
            let label = entry.sidebar_label(&self.saved_searches);
            nav_model = nav_model.insert(|b| {
                let b = b
                    .text(label)
                    .icon(icon::from_name("system-search-symbolic"))
                    .data(entry.id());
                if i == 0 { b.divider_above() } else { b }
            });
        }

        nav_model = nav_model.insert(|b| {
            b.text(fl!("trash"))
                .icon(icon::from_name(if self.trash_is_empty {
                    "user-trash-symbolic"
                } else {
                    "user-trash-full-symbolic"
                }))
                .data(Location::Trash)
                .divider_above()
        });

        if !MOUNTERS.is_empty() {
            nav_model = nav_model.insert(|b| {
                b.text(fl!("networks"))
                    .icon(icon::icon(
                        icon::from_name("network-workgroup-symbolic")
                            .size(16)
                            .handle(),
                    ))
                    .data(Location::Network(
                        "network:///".to_string(),
                        fl!("networks"),
                        None,
                    ))
                    .divider_above()
            });
        }

        // Collect all mounter items
        let mut nav_items = Vec::new();
        for (key, items) in &self.mounter_items {
            nav_items.extend(items.iter().map(|item| (*key, item)));
        }
        // Sort by name lexically
        nav_items.sort_by(|a, b| LANGUAGE_SORTER.compare(&a.1.name(), &b.1.name()));
        // Add items to nav model
        for (i, (key, item)) in nav_items.into_iter().enumerate() {
            nav_model = nav_model.insert(|mut b| {
                b = b.text(item.name()).data(MounterData(key, item.clone()));
                let uri = item.uri();
                if let Some(path) = item.path() {
                    if item.is_remote() {
                        b = b.data(Location::Network(uri, item.name(), Some(path)));
                    } else {
                        b = b.data(Location::Path(path));
                    }
                } else if !uri.is_empty() {
                    b = b.data(Location::Network(uri, item.name(), None));
                }
                if let Some(icon) = item.icon(true) {
                    b = b.icon(icon::icon(icon).size(16));
                }
                if item.is_mounted() {
                    b = b.closable();
                }
                if i == 0 {
                    b = b.divider_above();
                }
                b
            });
        }

        self.nav_model = nav_model.build();

        let tab_entity = self.tab_model.active();
        if let Some(tab) = self.tab_model.data::<Tab>(tab_entity) {
            self.activate_nav_model_location(&tab.location.clone());
        }
    }

    fn update_notification(&mut self) -> Task<Message> {
        // Handle closing notification if there are no operations
        if self.pending_operations.is_empty() {
            #[cfg(feature = "notify")]
            if let Some(notification_arc) = self.notification_opt.take() {
                return Task::future(async move {
                    tokio::task::spawn_blocking(move || {
                        //TODO: this is nasty
                        let notification_mutex = Arc::try_unwrap(notification_arc).unwrap();
                        let notification = notification_mutex.into_inner().unwrap();
                        notification.close();
                    })
                    .await
                    .unwrap();
                    cosmic::action::app(Message::MaybeExit)
                });
            }
        }

        Task::none()
    }

    fn update_tab_labels(&mut self) {
        if !matches!(self.mode, Mode::App) {
            return;
        }

        let mut groups = FxHashMap::<String, Vec<_>>::default();
        for entity in self.tab_model.iter() {
            if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                groups
                    .entry(tab.title())
                    .or_default()
                    .push((entity, &tab.location));
            }
        }

        let mut labels = Vec::with_capacity(self.tab_model.len());
        for (title, tabs) in groups {
            for &(entity, location) in &tabs {
                let label = if tabs.len() > 1
                    && let Some(context) =
                        tab_label_context(location, tabs.iter().map(|(_, loc)| *loc))
                {
                    format!("{context} — {title}")
                } else {
                    title.clone()
                };
                labels.push((entity, label));
            }
        }

        for (entity, label) in labels {
            if self.tab_model.text(entity) != Some(label.as_str()) {
                self.tab_model.text_set(entity, label);
            }
        }
    }

    fn update_title(&mut self) -> Task<Message> {
        self.update_tab_labels();
        let window_title = match self.tab_model.active_data::<Tab>() {
            Some(tab) => format!("{} — {}", tab.title(), fl!("cosmic-files")),
            None => fl!("cosmic-files"),
        };
        if let Some(window_id) = self.core.main_window_id() {
            self.set_window_title(window_title, window_id)
        } else {
            Task::none()
        }
    }

    fn update_watcher(&mut self) -> Task<Message> {
        let Some((watcher, old_paths)) = self.watcher_opt.take() else {
            // A pending update reconciles with the newest paths on delivery.
            return Task::none();
        };
        let new_paths: FxHashSet<_> = self
            .tab_model
            .iter()
            .filter(|entity| !self.pending_tab_locations.contains_key(entity))
            .filter_map(|entity| {
                self.tab_model
                    .data::<Tab>(entity)?
                    .location
                    .path_opt()
                    .cloned()
            })
            .collect();
        if old_paths == new_paths {
            self.watcher_opt = Some((watcher, old_paths));
            return Task::none();
        }
        Task::future(async move {
            let watcher_opt = reconcile_watcher(watcher, old_paths, new_paths.clone()).await;
            cosmic::action::app(Message::WatcherUpdated(
                WatcherWrapper { watcher_opt },
                new_paths,
            ))
        })
    }

    fn network_drive(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xxs, space_m, ..
        } = theme::spacing();
        let mut table = widget::column::with_capacity(8);
        for (i, line) in fl!("network-drive-schemes").lines().enumerate() {
            let mut row = widget::row::with_capacity(2);
            for part in line.split(',') {
                row = row.push(
                    widget::container(if i == 0 {
                        widget::text::heading(part.to_string())
                    } else {
                        widget::text::body(part.to_string())
                    })
                    .width(Length::Fill)
                    .padding(space_xxs),
                );
            }
            table = table.push(row);
            if i == 0 {
                table = table.push(widget::divider::horizontal::light());
            }
        }
        widget::column::with_children([
            widget::text::body(fl!("network-drive-description")).into(),
            table.into(),
        ])
        .spacing(space_m)
        .into()
    }

    fn desktop_view_options(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_m, space_l, ..
        } = theme::spacing();
        let config = self.config.desktop;

        let show_on_desktop = settings::section()
            .title(fl!("show-on-desktop"))
            .add(
                settings::item::builder(fl!("desktop-folder-content")).toggler(
                    config.show_content,
                    move |show_content| {
                        Message::DesktopConfig(DesktopConfig {
                            show_content,
                            ..config
                        })
                    },
                ),
            )
            .add(settings::item::builder(fl!("mounted-drives")).toggler(
                config.show_mounted_drives,
                move |show_mounted_drives| {
                    Message::DesktopConfig(DesktopConfig {
                        show_mounted_drives,
                        ..config
                    })
                },
            ))
            .add(settings::item::builder(fl!("trash-folder-icon")).toggler(
                config.show_trash,
                move |show_trash| {
                    Message::DesktopConfig(DesktopConfig {
                        show_trash,
                        ..config
                    })
                },
            ));

        let icon_size = config.icon_size;
        let grid_spacing = config.grid_spacing;
        let icon_size_and_spacing = settings::section()
            .title(fl!("icon-size-and-spacing"))
            .add(
                settings::item::builder(fl!("icon-size"))
                    .description(format!("{icon_size}%"))
                    .control(
                        widget::slider(50..=500, icon_size.get(), move |new_value| {
                            Message::DesktopConfig(DesktopConfig {
                                icon_size: NonZeroU16::new(new_value).unwrap_or(icon_size),
                                ..config
                            })
                        })
                        .step(25u16),
                    ),
            )
            .add(
                settings::item::builder(fl!("grid-spacing"))
                    .description(format!("{grid_spacing}%"))
                    .control(
                        widget::slider(50..=500, grid_spacing.get(), move |new_value| {
                            Message::DesktopConfig(DesktopConfig {
                                grid_spacing: NonZeroU16::new(new_value).unwrap_or(grid_spacing),
                                ..config
                            })
                        })
                        .step(25u16),
                    ),
            );

        widget::column::with_capacity(2)
            .padding([0, space_l, space_l, space_l])
            .spacing(space_m)
            .push(show_on_desktop)
            .push(icon_size_and_spacing)
            .into()
    }

    fn edit_history(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing { space_m, .. } = theme::spacing();

        let mut children = Vec::new();

        //TODO: get height from theme?
        let progress_bar_height = Length::Fixed(4.0);

        if !self.pending_operations.is_empty() {
            let mut section = widget::settings::section().title(fl!("pending"));
            for (id, (op, controller)) in self.pending_operations.iter().rev() {
                let progress = controller.progress();
                let waiting = self.dialog_pages.waiting_for_conflict(*id);
                if waiting {
                    section =
                        section.add(
                            widget::column::with_children([
                                widget::text::body(op.pending_text_with_progress(fl!(
                                    "operation-waiting-for-conflict"
                                )))
                                .into(),
                                widget::button::standard(fl!("cancel"))
                                    .on_press(Message::PendingCancel(*id))
                                    .into(),
                            ])
                            .spacing(theme::spacing().space_xxs),
                        );
                    continue;
                }
                section = section.add(widget::column::with_children([
                    widget::row::with_children([
                        widget::determinate_linear(progress)
                            .width(Length::Fill)
                            .girth(progress_bar_height)
                            .into(),
                        if controller.is_paused() {
                            widget::tooltip(
                                widget::button::icon(icon::from_name(
                                    "media-playback-start-symbolic",
                                ))
                                .on_press(Message::PendingPause(*id, false))
                                .padding(8),
                                widget::text::body(fl!("resume")),
                                widget::tooltip::Position::Top,
                            )
                            .into()
                        } else {
                            widget::tooltip(
                                widget::button::icon(icon::from_name(
                                    "media-playback-pause-symbolic",
                                ))
                                .on_press(Message::PendingPause(*id, true))
                                .padding(8),
                                widget::text::body(fl!("pause")),
                                widget::tooltip::Position::Top,
                            )
                            .into()
                        },
                        widget::tooltip(
                            widget::button::icon(icon::from_name("window-close-symbolic"))
                                .on_press(Message::PendingCancel(*id))
                                .padding(8),
                            widget::text::body(fl!("cancel")),
                            widget::tooltip::Position::Top,
                        )
                        .into(),
                    ])
                    .align_y(Alignment::Center)
                    .into(),
                    widget::text::body(op.pending_text(progress, controller.state())).into(),
                ]));
            }
            children.push(section.into());
        }

        if !self.failed_operations.is_empty() {
            let mut section = widget::settings::section().title(fl!("failed"));
            for (op, controller, error) in self.failed_operations.values().rev() {
                let progress = controller.progress();
                section = section.add(widget::column::with_children([
                    widget::text::body(op.pending_text(progress, controller.state())).into(),
                    widget::text::body(error).into(),
                ]));
            }
            children.push(section.into());
        }

        if !self.complete_operations.is_empty() {
            let mut section = widget::settings::section().title(fl!("complete"));
            for op in self.complete_operations.values().rev() {
                section = section.add(widget::text::body(op.completed_text()));
            }
            children.push(section.into());
        }

        if !self.cancelled_transfers.is_empty() {
            let mut section = widget::settings::section().title(fl!("cancelled"));
            for (op, count, examples) in self.cancelled_transfers.values().rev() {
                let mut summary = widget::column::with_children([
                    widget::text::body(op.pending_text_with_progress(fl!("cancelled"))).into(),
                    widget::text::body(if *count == 0 {
                        fl!("transfer-cancelled-no-confirmed-output")
                    } else {
                        fl!("transfer-cancelled-placed", count = count.to_owned())
                    })
                    .into(),
                ]);
                for path in examples {
                    summary = summary.push(widget::text::body(path.to_string_lossy().into_owned()));
                }
                section = section.add(summary.spacing(theme::spacing().space_xxs));
            }
            children.push(section.into());
        }

        if children.is_empty() {
            children.push(widget::text::body(fl!("no-history")).into());
        }

        widget::column::with_children(children)
            .spacing(space_m)
            .into()
    }

    fn preview<'a>(
        &'a self,
        entity_opt: &Option<Entity>,
        kind: &'a PreviewKind,
        context_drawer: bool,
    ) -> Element<'a, tab::Message> {
        let cosmic_theme::Spacing { space_l, .. } = theme::spacing();

        let mut children = Vec::with_capacity(1);
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        let military_time = self.config.tab.military_time;
        match kind {
            PreviewKind::Custom(PreviewItem(item)) => {
                children.push(item.preview_view(Some(&self.mime_app_cache), military_time));
            }
            PreviewKind::Location(location) => {
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    for item in items {
                        if item.location_opt.as_ref() == Some(location) {
                            children
                                .push(item.preview_view(Some(&self.mime_app_cache), military_time));
                            // Only show one property view to avoid issues like hangs when generating
                            // preview images on thousands of files
                            break;
                        }
                    }
                }
            }
            PreviewKind::Selected => {
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    let preview_opt = {
                        let mut selected = items.iter().filter(|item| item.state.selected);

                        match (selected.next(), selected.next()) {
                            // At least two selected items
                            (Some(_), Some(_)) => {
                                Some(tab.multi_preview_view(Some(&self.mime_app_cache)))
                            }
                            // Exactly one selected item
                            (Some(item), None) => {
                                Some(item.preview_view(Some(&self.mime_app_cache), military_time))
                            }
                            // No selected items
                            _ => None,
                        }
                    };

                    if let Some(preview) = preview_opt {
                        children.push(preview);
                    }

                    if children.is_empty()
                        && let Some(item) = &tab.parent_item_opt
                    {
                        children.push(item.preview_view(Some(&self.mime_app_cache), military_time));
                    }
                }
            }
        }
        widget::column::with_children(children)
            .padding(if context_drawer {
                [0, 0, 0, 0]
            } else {
                [0, space_l, space_l, space_l]
            })
            .into()
    }

    fn settings(&self) -> Element<'_, Message> {
        let tab_config = self.config.tab;

        // TODO: Should dialog be updated here too?
        settings::view_column(vec![
            settings::section()
                .title(fl!("appearance"))
                .add({
                    let app_theme_selected = match self.config.app_theme {
                        AppTheme::Dark => 1,
                        AppTheme::Light => 2,
                        AppTheme::System => 0,
                    };
                    settings::item::builder(fl!("theme")).control(widget::dropdown(
                        &self.app_themes,
                        Some(app_theme_selected),
                        move |index| {
                            Message::AppTheme(match index {
                                1 => AppTheme::Dark,
                                2 => AppTheme::Light,
                                _ => AppTheme::System,
                            })
                        },
                    ))
                })
                .add(
                    settings::item::builder(fl!("list-density")).control(widget::dropdown(
                        vec![fl!("list-density-comfortable"), fl!("list-density-compact")],
                        Some(usize::from(tab_config.list_density == ListDensity::Compact)),
                        move |index| {
                            Message::TabConfig(TabConfig {
                                list_density: if index == 1 {
                                    ListDensity::Compact
                                } else {
                                    ListDensity::Comfortable
                                },
                                ..tab_config
                            })
                        },
                    )),
                )
                .into(),
            settings::section()
                .title(fl!("type-to-search"))
                .add(
                    settings::item::builder(fl!("type-to-search-recursive")).radio(
                        TypeToSearch::Recursive,
                        Some(self.config.type_to_search),
                        Message::SetTypeToSearch,
                    ),
                )
                .add(
                    settings::item::builder(fl!("type-to-search-enter-path")).radio(
                        TypeToSearch::EnterPath,
                        Some(self.config.type_to_search),
                        Message::SetTypeToSearch,
                    ),
                )
                .add(settings::item::builder(fl!("type-to-search-select")).radio(
                    TypeToSearch::SelectByPrefix,
                    Some(self.config.type_to_search),
                    Message::SetTypeToSearch,
                ))
                .into(),
            settings::section()
                .title(fl!("other"))
                .add({
                    settings::item::builder(fl!("single-click")).toggler(
                        tab_config.single_click,
                        move |single_click| {
                            Message::TabConfig(TabConfig {
                                single_click,
                                ..tab_config
                            })
                        },
                    )
                })
                .add({
                    settings::item::builder(fl!("show-recents"))
                        .toggler(self.config.show_recents, Message::SetShowRecents)
                })
                .add(
                    settings::item::builder(fl!("workspace-restore-on-launch"))
                        .toggler(self.config.restore_workspace, Message::SetRestoreWorkspace),
                )
                .into(),
        ])
        .into()
    }

    fn edit_favorites(&mut self, edit: impl FnOnce(&mut Vec<Favorite>)) -> Task<Message> {
        match self
            .config
            .edit_favorites(self.config_handler.as_ref(), edit)
        {
            Ok(true) => self.update_config(),
            Ok(false) => Task::none(),
            Err(error) => {
                log::warn!("could not edit sidebar favorites: {error}");
                Task::none()
            }
        }
    }

    fn add_favorites(&mut self, new: impl IntoIterator<Item = Favorite>) -> Task<Message> {
        self.edit_favorites(|favorites| {
            for favorite in new {
                if !favorites
                    .iter()
                    .any(|existing| existing.path_opt() == favorite.path_opt())
                {
                    favorites.push(favorite);
                }
            }
        })
    }

    fn update_favorites(
        &mut self,
        path_changes: &[(impl AsRef<Path>, impl AsRef<Path>)],
    ) -> Task<Message> {
        if path_changes.is_empty() {
            return Task::none();
        }
        let mut guarded = Vec::new();
        let update_locations = self.edit_favorites(|favorites| {
            for favorite in favorites {
                let path = match favorite {
                    Favorite::Path(path) | Favorite::Named { path, .. } => path.as_path(),
                    Favorite::PinnedFile { path, .. } => Path::new(path),
                    _ => continue,
                };
                let Some(target) = path_changes.iter().find_map(|(from, to)| {
                    let relative = path.strip_prefix(from.as_ref()).ok()?;
                    Some(if relative.as_os_str().is_empty() {
                        to.as_ref().to_path_buf()
                    } else {
                        to.as_ref().join(relative)
                    })
                }) else {
                    continue;
                };
                match favorite {
                    Favorite::Path(_) => *favorite = Favorite::from_path(target),
                    Favorite::Named { path, .. } => *path = target,
                    Favorite::PinnedFile {
                        path,
                        identity: None,
                        ..
                    } => *path = target.into_os_string(),
                    Favorite::PinnedFile {
                        identity: Some(_), ..
                    } => guarded.push((favorite.clone(), target)),
                    _ => unreachable!("only path-based favorites can move"),
                }
            }
        });
        if guarded.is_empty() {
            return update_locations;
        }
        let verify_items = Task::future(async move {
            let moved = tokio::task::spawn_blocking(move || {
                guarded.retain(|(favorite, target)| {
                    matches!(favorite, Favorite::PinnedFile { identity: Some(identity), .. }
                        if identity.revalidate(target).is_ok())
                });
                guarded
            })
            .await
            .unwrap_or_default();
            cosmic::action::app(Message::FilePinsMoved(moved))
        });
        Task::batch([update_locations, verify_items])
    }
}

/// Implement [`Application`] to integrate with COSMIC.
impl Application for App {
    /// Default async executor to use with the app.
    type Executor = executor::Default;

    /// Argument received
    type Flags = Flags;

    /// Message type specific to our [`App`].
    type Message = Message;

    /// The unique application ID to supply to the window manager.
    const APP_ID: &'static str = "com.system76.CosmicFiles";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Creates the application, and optionally emits command on initialize.
    fn init(mut core: Core, flags: Self::Flags) -> (Self, Task<Self::Message>) {
        core.window.context_is_overlay = false;
        match flags.mode {
            Mode::App => {
                core.window.show_context = flags.config.show_details;
            }
            Mode::Desktop => {
                core.window.content_container = false;
                core.window.show_window_menu = false;
                core.window.show_headerbar = false;
                core.window.sharp_corners = false;
                core.window.show_maximize = false;
                core.window.show_minimize = false;
                core.window.use_template = true;
            }
        }

        let app_themes = vec![fl!("match-desktop"), fl!("dark"), fl!("light")];

        let key_binds = key_binds(&match flags.mode {
            Mode::App => tab::Mode::App,
            Mode::Desktop => tab::Mode::Desktop,
        });

        // Create a dedicated thread for the compio runtime to handle operations on.
        // Supports io_uring on Linux, IOPC on Windows, and polling everywhere else.
        let (compio_tx, mut compio_rx) = mpsc::channel(1);
        let tokio_handle = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let _tokio = tokio_handle.enter();
            compio::runtime::RuntimeBuilder::new()
                .build()
                .unwrap()
                .block_on(async move {
                    while let Some(task) = compio_rx.recv().await {
                        compio::runtime::spawn(task).detach();
                    }
                });
        });

        let about = About::default()
            .name(fl!("cosmic-files"))
            .icon(icon::from_name(Self::APP_ID))
            .version(env!("CARGO_PKG_VERSION"))
            .author("System76")
            .comments(fl!("comment"))
            .license("GPL-3.0-only")
            .license_url("https://spdx.org/licenses/GPL-3.0-only")
            .developers([("System76", "info@system76.com")])
            .links([
                (fl!("repository"), "https://github.com/pop-os/cosmic-files"),
                (
                    fl!("support"),
                    "https://github.com/pop-os/cosmic-files/issues",
                ),
            ]);

        if matches!(flags.mode, Mode::Desktop) {
            core.set_auto_blur(Auto::Window | Auto::Popup);
        }
        let mut app = Self {
            core,
            about,
            nav_bar_context_id: segmented_button::Entity::null(),
            nav_model: segmented_button::ModelBuilder::default().build(),
            tab_model: segmented_button::ModelBuilder::default().build(),
            closed_tabs: ClosedTabs::default(),
            split_panes: None,
            split_views_visible: Cell::new(false),
            saved_searches: Vec::new(),
            pending_tab_locations: FxHashMap::default(),
            owns_workspace: !flags.explicit_launch && matches!(flags.mode, Mode::App),
            workspace_clear_pending: false,
            workspace_window_closing: false,
            config_handler: flags.config_handler,
            state_handler: flags.state_handler,
            config: flags.config,
            state: flags.state,
            mode: flags.mode,
            app_themes,
            compio_tx,
            context_page: ContextPage::Preview(None, PreviewKind::Selected),
            dialog_pages: DialogPages::new(),
            dialog_text_input: widget::Id::new("Dialog Text Input"),
            key_binds,
            margin: FxHashMap::default(),
            mime_app_cache: MimeAppCache::new(),
            modifiers: Modifiers::empty(),
            mounter_items: FxHashMap::default(),
            must_save_sort_names: false,
            network_drive_connecting: None,
            network_drive_input: String::new(),
            #[cfg(feature = "notify")]
            notification_opt: None,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            overlap: FxHashMap::default(),
            pending_operation_id: 0,
            compact_details_close_id: widget::Id::unique(),
            pending_operations: BTreeMap::new(),
            progress_operations: BTreeSet::new(),
            complete_operations: BTreeMap::new(),
            failed_operations: BTreeMap::new(),
            cancelled_transfers: BTreeMap::new(),
            #[cfg(feature = "a11y")]
            operation_announcement: OperationAnnouncement::new(),
            search_id: widget::Id::new("File Search"),
            search_focused: false,
            search_composing: false,
            size: None,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            surface_ids: FxHashMap::default(),
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            surface_names: FxHashMap::default(),
            toasts: widget::toaster::Toasts::new(Message::CloseToast),
            watcher_opt: None,
            sidebar_storage: SidebarStorage::default(),
            trash_icon_requests: StorageRequests::default(),
            trash_is_empty: true,
            windows: FxHashMap::default(),
            nav_dnd_hover: None,
            tab_dnd_hover: None,
            type_select_prefix: String::new(),
            type_select_last_key: None,
            nav_drag_id: DragId::new(),
            tab_drag_id: DragId::new(),
            auto_scroll_speed: None,
            file_dialog_opt: None,
            file_dialog_source_guards: Vec::new(),
            destination_dialog_id: 0,
            cut_source_guards: Vec::new(),
            clipboard_cache: ClipboardCache::Empty,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            layer_sizes: FxHashMap::default(),
        };

        let mut commands = vec![app.update_config(), app.update(Message::CheckClipboard)];

        if matches!(app.mode, Mode::App)
            && !flags.explicit_launch
            && app.config.restore_workspace
            && let Some(snapshot) = app.state.workspace.clone()
        {
            commands.push(app.restore_workspace_snapshot(snapshot));
        }

        for location in flags.locations {
            if matches!(app.mode, Mode::App)
                && let Location::Path(path) = &location
            {
                let pending = PendingTabLocation::CommandLine(path.clone());
                let (entity, task) = app.open_tab_entity(
                    location,
                    true,
                    None,
                    widget::Id::unique(),
                    None,
                    None,
                    true,
                );
                app.pending_tab_locations.insert(entity, pending);
                commands.push(task);
                commands.push(app.resolve_pending_tab_location(entity));
            } else {
                commands.push(app.open_tab(location, true, None));
            }
        }
        for location in flags.uris {
            if let Some(e) = app.nav_model.iter().find(|e| {
                app.nav_model.data::<Location>(*e).is_some_and(
                    |l| matches!(l, Location::Network(uri, ..) if *uri == *location.as_str()),
                )
            }) {
                commands.push(cosmic::task::message(cosmic::Action::App(
                    Message::NetworkDriveOpenEntityAfterMount { entity: e },
                )));
            }
        }

        if app.tab_model.entity_at(0).is_none() {
            if let Ok(current_dir) = env::current_dir() {
                commands.push(app.open_tab(Location::Path(current_dir), true, None));
            } else {
                commands.push(app.open_tab(Location::Path(home_dir()), true, None));
            }
        }

        (app, Task::batch(commands))
    }

    fn nav_bar(&self) -> Option<Element<'_, cosmic::Action<Self::Message>>> {
        if !self.core.nav_bar_active() {
            return None;
        }

        let nav_model = self.nav_model()?;

        let nav = cosmic::widget::nav_bar(nav_model, |entity| {
            cosmic::Action::Cosmic(cosmic::app::Action::NavBar(entity))
        })
        .drag_id(self.nav_drag_id)
        .on_dnd_enter(|entity, _| cosmic::Action::App(Message::DndEnterNav(entity)))
        .on_dnd_leave(|_| cosmic::Action::App(Message::DndExitNav))
        .on_dnd_drop(|entity, data, action| {
            cosmic::Action::App(Message::DndDropNav(entity, data, action))
        })
        .on_context(|entity| cosmic::Action::App(Message::NavBarContext(entity)))
        .on_close(|entity| cosmic::Action::App(Message::NavBarClose(entity)))
        .on_middle_press(|entity| {
            cosmic::Action::App(Message::NavMenuAction(NavMenuAction::OpenInNewTab(entity)))
        })
        .context_menu(self.nav_context_menu())
        .close_icon(icon::from_name("media-eject-symbolic").size(16).icon());

        // Like the file-list menus, folder shortcuts use the window overlay.
        let mut nav = nav.into_container();

        if !self.core.is_condensed() {
            nav = nav.max_width(280);
        }

        Some(Element::from(
            nav.width(Length::Shrink).height(Length::Fill),
        ))
    }

    fn nav_context_menu(&self) -> Option<Vec<widget::menu::Tree<cosmic::Action<Self::Message>>>> {
        let items = self.nav_model.iter().map(|entity| {
            if let Some(id) = self.nav_model.data::<SavedSearchId>(entity).copied() {
                let mut actions = Vec::with_capacity(3);
                if self.saved_search(id).is_some() {
                    actions.push(widget::menu::Item::Button(
                        fl!("run-saved-search"),
                        None,
                        NavMenuAction::OpenSavedSearch(id),
                    ));
                    actions.push(widget::menu::Item::Button(
                        fl!("edit-saved-search"),
                        None,
                        NavMenuAction::EditSavedSearch(id),
                    ));
                }
                actions.push(widget::menu::Item::Button(
                    fl!("remove-saved-search"),
                    None,
                    NavMenuAction::RemoveSavedSearch(id),
                ));
                return actions;
            }
            let favorite = self.nav_model.data::<Favorite>(entity);
            let guarded = matches!(
                favorite,
                Some(Favorite::PinnedFile {
                    identity: Some(_),
                    ..
                })
            );
            let location_opt = self.nav_model.data::<Location>(entity);

            let path_kind = if guarded {
                Some(false)
            } else {
                location_opt
                    .and_then(Location::path_opt)
                    .map(|path| self.sidebar_storage.is_directory(path))
            };

            let mut items: Vec<widget::menu::Item<NavMenuAction, String>> = Vec::with_capacity(7);

            if path_kind == Some(false) {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("open"),
                    None,
                    NavMenuAction::Open(entity),
                ));
                if !guarded {
                    items.push(cosmic::widget::menu::Item::Button(
                        fl!("menu-open-with"),
                        None,
                        NavMenuAction::OpenWith(entity),
                    ));
                }
            } else {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("open-in-new-tab"),
                    None,
                    NavMenuAction::OpenInNewTab(entity),
                ));
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("open-in-new-window"),
                    None,
                    NavMenuAction::OpenInNewWindow(entity),
                ));
            }
            if let Some(is_dir) = path_kind
                && !guarded
            {
                let selected_dir = usize::from(is_dir);
                let action_items: Vec<_> = self
                    .config
                    .context_actions
                    .iter()
                    .enumerate()
                    .filter(|(_, action)| action.matches_selection(1, selected_dir))
                    .map(|(i, action)| {
                        cosmic::widget::menu::Item::Button(
                            action.name.clone(),
                            None,
                            NavMenuAction::RunContextAction(entity, i),
                        )
                    })
                    .collect();

                if !action_items.is_empty() {
                    items.push(cosmic::widget::menu::Item::Divider);
                    items.extend(action_items);
                }
            }
            items.push(cosmic::widget::menu::Item::Divider);
            if matches!(location_opt, Some(Location::Path(..))) {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("show-details"),
                    None,
                    NavMenuAction::Preview(entity),
                ));
            }
            items.push(cosmic::widget::menu::Item::Divider);
            if matches!(favorite, Some(Favorite::PinnedFile { .. })) {
                items.push(widget::menu::Item::Button(
                    fl!("file-pin-reselect"),
                    None,
                    NavMenuAction::ReselectFilePin(entity),
                ));
            }
            if favorite.is_some() {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("change-sidebar-label"),
                    None,
                    NavMenuAction::ChangeSidebarLabel(entity),
                ));
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("remove-from-sidebar"),
                    None,
                    NavMenuAction::RemoveFromSidebar(entity),
                ));
            }

            if matches!(location_opt, Some(Location::Recents)) && has_recents() {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("clear-recents-history"),
                    None,
                    NavMenuAction::ClearRecents,
                ));
            }

            if matches!(location_opt, Some(Location::Trash)) && !self.trash_is_empty {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("empty-trash"),
                    None,
                    NavMenuAction::EmptyTrash,
                ));
            }
            items
        });

        Some(cosmic::widget::menu::nav_context(
            &HashMap::new(),
            items.collect(),
        ))
    }

    fn nav_model(&self) -> Option<&segmented_button::SingleSelectModel> {
        match self.mode {
            Mode::App => Some(&self.nav_model),
            Mode::Desktop => None,
        }
    }

    fn on_nav_select(&mut self, entity: Entity) -> Task<Self::Message> {
        self.nav_model.activate(entity);
        if let Some(id) = self.nav_model.data::<SavedSearchId>(entity).copied() {
            return self.open_saved_search(id);
        }
        if let Some(
            favorite @ Favorite::PinnedFile {
                identity: Some(_), ..
            },
        ) = self.nav_model.data::<Favorite>(entity)
        {
            return Self::open_file_pin(favorite.clone());
        }
        if let Some(location) = self.nav_model.data::<Location>(entity) {
            let should_open = match location {
                #[cfg(feature = "gvfs")]
                Location::Network(uri, name, Some(path))
                    if !path.try_exists().unwrap_or_default() =>
                {
                    let mut found = false;

                    if let Some(key) = self
                        .mounter_items
                        .iter()
                        .find_map(|(k, items)| {
                            items.iter().find_map(|item| {
                                found |= item.path().is_some_and(|p| path.starts_with(&p))
                                    || item.name() == *name
                                    || item.uri() == *uri;
                                (!item.is_mounted() && found).then_some(*k)
                            })
                        })
                        .or(if found {
                            None
                        } else {
                            // TODO do we need to choose the correct mounter?
                            self.mounter_items.keys().copied().next()
                        })
                        && let Some(mounter) = MOUNTERS.get(&key)
                    {
                        return mounter.network_drive(uri.clone()).map(move |mounted| {
                            if mounted {
                                cosmic::Action::App(Message::NetworkDriveOpenEntityAfterMount {
                                    entity,
                                })
                            } else {
                                cosmic::action::none()
                            }
                        });
                    }

                    log::warn!(
                        "failed to open favorite, path does not exist: {}",
                        path.display()
                    );
                    return self.push_dialog(
                        DialogPage::FavoritePathError {
                            path: path.clone(),
                            entity,
                        },
                        Some(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                    );
                }
                Location::Path(path) | Location::Network(_, _, Some(path)) => {
                    match path.try_exists() {
                        Ok(true) => true,
                        Ok(false) => {
                            log::warn!(
                                "failed to open favorite, path does not exist: {}",
                                path.display()
                            );
                            return self.push_dialog(
                                DialogPage::FavoritePathError {
                                    path: path.clone(),
                                    entity,
                                },
                                Some(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                            );
                        }
                        Err(err) => {
                            log::warn!(
                                "failed to open favorite for path: {}, {}",
                                path.display(),
                                err
                            );
                            return self.push_dialog(
                                DialogPage::FavoritePathError {
                                    path: path.clone(),
                                    entity,
                                },
                                Some(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                            );
                        }
                    }
                }

                _ => true,
            };

            if should_open {
                let message = Message::TabMessage(None, tab::Message::Location(location.clone()));
                return self.update(message);
            }
        }
        if let Some(data) = self.nav_model.data::<MounterData>(entity)
            && let Some(mounter) = MOUNTERS.get(&data.0)
        {
            return mounter
                .mount(data.1.clone())
                .map(|()| cosmic::action::none());
        }
        Task::none()
    }

    fn on_app_exit(&mut self) -> Option<Message> {
        Some(Message::WindowClose)
    }

    fn on_close_requested(&self, id: window::Id) -> Option<Self::Message> {
        Some(Message::WindowCloseRequested(id))
    }

    fn on_context_drawer(&mut self) -> Task<Self::Message> {
        if let ContextPage::Preview(..) = self.context_page {
            // Persist state of preview page
            if self.core.window.show_context != self.config.show_details {
                return self.update(Message::Preview(None));
            }
        }
        Task::none()
    }

    fn on_escape(&mut self) -> Task<Self::Message> {
        let entity = self.tab_model.active();

        // Close dialog if open
        if let Some((_page, task)) = self.dialog_pages.pop_front() {
            return task;
        }

        // Close gallery mode if open
        if self
            .tab_model
            .data::<Tab>(entity)
            .is_some_and(|tab| tab.gallery)
        {
            return self.update(Message::TabMessage(
                Some(entity),
                tab::Message::Gallery(false),
            ));
        }

        if self.uses_compact_details() {
            return self.update(Message::CloseCompactDetails);
        }

        if self.search_get().is_some() {
            if std::mem::take(&mut self.search_composing) {
                self.search_focused = true;
                return widget::text_input::focus(self.search_id.clone());
            }
            return self.search_set_active(None);
        }

        // Close menus and context panes in order per message
        // Why: It'd be weird to close everything all at once
        // Usually, the Escape key (for example) closes menus and panes one by one instead
        // of closing everything on one press
        if self.core.window.show_context {
            self.set_show_context(false);
            return cosmic::task::message(cosmic::action::app(Message::SetShowDetails(false)));
        }
        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
            if tab.edit_location.is_some() {
                tab.edit_location = None;
                return Task::none();
            }

            if tab.folder_filter_active() {
                return self.update(Message::TabMessage(
                    Some(entity),
                    tab::Message::FolderFilterClear,
                ));
            }

            let had_focused_button = tab.select_focus_id().is_some();
            if tab.select_none() {
                if had_focused_button {
                    // Unfocus if there was a focused button
                    return widget::button::focus(widget::Id::unique());
                }
                return Task::none();
            }
        }

        Task::none()
    }

    /// Handle application events here.
    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        // Helper for updating config values efficiently
        macro_rules! config_set {
            ($name: ident, $value: expr) => {
                match &self.config_handler {
                    Some(config_handler) => {
                        match paste::paste! { self.config.[<set_ $name>](config_handler, $value) } {
                            Ok(_) => {}
                            Err(err) => {
                                log::warn!(
                                    "failed to save config {:?}: {}",
                                    stringify!($name),
                                    err
                                );
                            }
                        }
                    }
                    None => {
                        self.config.$name = $value;
                        log::warn!(
                            "failed to save config {:?}: no config handler",
                            stringify!($name)
                        );
                    }
                }
            };
        }

        match message {
            Message::SplitToggle => {
                if !matches!(self.mode, Mode::App)
                    || self.dialog_pages.front().is_some()
                    || self.file_dialog_opt.is_some()
                {
                    return Task::none();
                }
                if self.split_panes.take().is_some() {
                    self.split_views_visible.set(false);
                    return Task::none();
                }
                let left = self.tab_model.active();
                if self.tab_model.data::<Tab>(left).is_none() {
                    return Task::none();
                }
                let (location, view) = self.resolved_tab(left).map_or_else(
                    || (Location::Path(home_dir()), None),
                    |tab| (tab.location.clone(), Some(ClosedTabView::from_tab(tab))),
                );
                let (right, task) = self.open_tab_entity(
                    location,
                    false,
                    None,
                    widget::Id::unique(),
                    None,
                    view,
                    false,
                );
                self.split_panes = Some(PanePair { left, right });
                return task;
            }
            Message::FocusOtherPane => {
                if self.dialog_pages.front().is_some() || self.file_dialog_opt.is_some() {
                    return Task::none();
                }
                if let Some(other) = self
                    .split_panes
                    .and_then(|panes| panes.other(self.tab_model.active()))
                {
                    return self.update(Message::TabActivate(other));
                }
            }
            Message::SwapPanes => {
                if self.dialog_pages.front().is_some() || self.file_dialog_opt.is_some() {
                    return Task::none();
                }
                if let Some(panes) = self.split_panes.as_mut() {
                    std::mem::swap(&mut panes.left, &mut panes.right);
                }
            }
            Message::TransferToOtherPane {
                source,
                destination,
                move_files,
            } => {
                if source == self.tab_model.active()
                    && self.split_panes.and_then(|panes| panes.other(source)) == Some(destination)
                {
                    return self.confirm_pane_transfer(source, destination, move_files);
                }
            }
            Message::RestoreWorkspace => {
                if let Some(handler) = self.state_handler.clone() {
                    return Task::future(async move {
                        let snapshot = tokio::task::spawn_blocking(move || {
                            handler
                                .get_local::<Option<WorkspaceSnapshot>>("workspace")
                                .ok()
                                .flatten()
                        })
                        .await
                        .ok()
                        .flatten();
                        cosmic::action::app(Message::WorkspaceRestored(snapshot))
                    });
                }
            }
            Message::WorkspaceRestored(snapshot) => {
                if let Some(snapshot) = snapshot.filter(WorkspaceSnapshot::supported) {
                    return self.restore_workspace_snapshot(snapshot);
                }
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("workspace-none-saved")))
                    .map(cosmic::Action::App);
            }
            Message::ClearWorkspace => {
                if !self.workspace_clear_pending
                    && !self.workspace_window_closing
                    && let Some(handler) = self.state_handler.clone()
                {
                    self.workspace_clear_pending = true;
                    self.owns_workspace = false;
                    return Task::future(async move {
                        let result = tokio::task::spawn_blocking(move || {
                            handler.set("workspace", Option::<WorkspaceSnapshot>::None)
                        })
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result.map_err(|error| error.to_string()));
                        cosmic::action::app(Message::WorkspaceCleared(result))
                    });
                }
            }
            Message::WorkspaceCleared(result) => {
                self.workspace_clear_pending = false;
                if std::mem::take(&mut self.workspace_window_closing) {
                    return self.update(Message::WindowClose);
                }
                let label = match result {
                    Ok(()) => {
                        self.state.workspace = None;
                        self.owns_workspace = false;
                        fl!("workspace-cleared")
                    }
                    Err(error) => {
                        log::warn!("failed to clear workspace state: {error}");
                        fl!("workspace-clear-failed")
                    }
                };
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(label))
                    .map(cosmic::Action::App);
            }
            Message::SetRestoreWorkspace(enabled) => {
                config_set!(restore_workspace, enabled);
            }
            Message::WorkspaceTabResolved(entity, id, result) => {
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && self.pending_tab_locations.contains_key(&entity)
                    && tab.storage_scans.complete(id)
                {
                    let ResolvedWorkspaceTab {
                        location,
                        search,
                        selected_path,
                        scanned,
                        directory_identity,
                    } = match result {
                        Ok(target) => target,
                        Err(error) => {
                            tab.storage_error = Some(error);
                            return Task::none();
                        }
                    };
                    let pending = self.pending_tab_locations.remove(&entity);
                    tab.change_location(&location, None);
                    tab.directory_identity = directory_identity;
                    tab.history = vec![tab.location.clone()];
                    tab.history_i = 0;
                    if matches!(pending, Some(PendingTabLocation::Workspace(_))) {
                        tab.reopened_sort_location = Some(tab.location.clone());
                    }
                    if let Some(search) = search {
                        tab.config.show_hidden = search.show_hidden;
                        tab.saved_search_id = Some(search.id);
                        tab.restore_search_preferences(search.preferences);
                    }
                    if let Some(PendingTabLocation::Reopen(closed)) = pending {
                        if let Location::Search(_, _, show_hidden, _) = &location {
                            tab.config.show_hidden = *show_hidden;
                        }
                        closed.view.restore(tab);
                        tab.restore_scroll_anchor(closed.anchor);
                    }
                    let location = tab.location.clone();
                    let scan_message = scanned.map(|scanned| {
                        let id = tab.storage_scans.start().id();
                        Message::TabRescan(entity, id, location.clone(), scanned, None)
                    });
                    if self.tab_model.active() == entity {
                        self.activate_nav_model_location(&location);
                    }
                    let reload = match scan_message {
                        Some(message) => self.update(message),
                        None => {
                            self.rescan_tab(entity, location, selected_path.map(|path| vec![path]))
                        }
                    };
                    return Task::batch([self.update_title(), self.update_watcher(), reload]);
                }
            }
            Message::WorkspaceCloseReady(window_id, result) => {
                if let Err(error) = result {
                    log::warn!("failed to persist workspace state: {error}");
                }
                self.workspace_window_closing = false;
                if self.core.main_window_id() == Some(window_id) {
                    return self.close_main_window(window_id);
                }
            }
            Message::SaveSearch(entity) => {
                if !matches!(self.mode, Mode::App) {
                    return Task::none();
                }
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Location::Search(SearchLocation::Path(root), query, hidden, _) =
                        &tab.location
                    && !query.trim().is_empty()
                    && let Some(status) = tab.search_status()
                {
                    let editor = SavedSearchEditor {
                        existing: None,
                        label: query.clone(),
                        root: root.clone(),
                        root_input: None,
                        query: query.clone(),
                        show_hidden: *hidden,
                        preferences: SearchPreferences {
                            order: status.order,
                            filter: status.filter,
                            traversal: status.traversal,
                        },
                    };
                    return self.push_dialog(
                        DialogPage::SavedSearch(editor),
                        Some(self.dialog_text_input.clone()),
                    );
                }
            }
            Message::SavedSearchList(searches) => {
                if self.saved_searches != searches {
                    self.saved_searches = searches;
                    let saved_ids: FxHashSet<_> = self
                        .saved_searches
                        .iter()
                        .filter_map(|search| match search {
                            SavedSearchEntry::Ready(search) => Some(search.id),
                            SavedSearchEntry::Unreadable(_) => None,
                        })
                        .collect();
                    let tabs: Vec<_> = self.tab_model.iter().collect();
                    for entity in tabs {
                        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                            && tab
                                .saved_search_id
                                .is_some_and(|id| !saved_ids.contains(&id))
                        {
                            tab.saved_search_id = None;
                        }
                    }
                    self.update_nav_model();
                }
            }
            Message::SavedSearchSaved(result) => match result {
                Ok(searches) => return self.update(Message::SavedSearchList(searches)),
                Err(error) => {
                    log::warn!("could not update saved search: {error}");
                    return self.saved_search_error(fl!("saved-search-update-failed"), None);
                }
            },
            Message::SavedSearchOpened(search, result) => {
                if self.saved_search(search.id) != Some(&search) {
                    return Task::none();
                }
                match result {
                    Ok(location) => {
                        let entity = self.tab_model.active();
                        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                            && tab.saved_search_id == Some(search.id)
                        {
                            tab.config.show_hidden = search.show_hidden;
                            tab.change_location(&location, None);
                            tab.saved_search_id = Some(search.id);
                            tab.restore_search_preferences(search.preferences);
                            return Task::batch([
                                self.update_title(),
                                self.update_watcher(),
                                self.rescan_tab(entity, location, None),
                            ]);
                        }
                        let view = ClosedTabView {
                            view: self.config.tab.view,
                            sort: (HeadingOptions::Name, true),
                            search: Some(search.preferences),
                        };
                        let (entity, task) = self.open_tab_entity(
                            location,
                            true,
                            None,
                            widget::Id::unique(),
                            None,
                            Some(view),
                            false,
                        );
                        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                            tab.saved_search_id = Some(search.id);
                            let location = tab.location.clone();
                            self.activate_nav_model_location(&location);
                        }
                        return task;
                    }
                    Err(error) => {
                        log::warn!("could not reopen saved search folder: {error}");
                        return self.saved_search_error(
                            fl!("saved-search-folder-unavailable", name = search.label),
                            Some(search.id),
                        );
                    }
                }
            }
            Message::FilePinOpened(favorite, result) => {
                if !self
                    .config
                    .favorites
                    .iter()
                    .any(|candidate| candidate.same_file_pin(&favorite))
                {
                    return Task::none();
                }
                if result.is_ok()
                    && let Some(path) = favorite.path_opt()
                {
                    return self.open_file(&[path]);
                }
                return self.push_dialog(DialogPage::FilePinUnavailable(favorite), None);
            }
            Message::FilePinReselected(id, favorite, result) => {
                if id != self.destination_dialog_id {
                    return Task::none();
                }
                let Some(dialog) = self.file_dialog_opt.take() else {
                    return Task::none();
                };
                self.windows.remove(&dialog.window_id());
                if let DialogResult::Open(paths) = result
                    && let Some(path) = paths.into_iter().next()
                {
                    return Task::future(async move {
                        let chosen = path.clone();
                        let identity =
                            tokio::task::spawn_blocking(move || FilePinIdentity::capture(&chosen))
                                .await
                                .map_err(|_| io::ErrorKind::Other)
                                .and_then(|result| result.map_err(|error| error.kind()));
                        cosmic::action::app(Message::FilePinRebound(favorite, path, identity))
                    });
                }
            }
            Message::FilePinRebound(favorite, target, result) => {
                let identity = match result {
                    Ok(identity) => identity,
                    Err(error) => {
                        log::warn!("could not verify selected file pin: {error}");
                        return self.push_dialog(DialogPage::FilePinUnavailable(favorite), None);
                    }
                };
                return self.edit_favorites(|favorites| {
                    if let Some(Favorite::PinnedFile {
                        path,
                        identity: previous,
                        ..
                    }) = favorites
                        .iter_mut()
                        .find(|candidate| candidate.same_file_pin(&favorite))
                    {
                        *path = target.into_os_string();
                        *previous = identity;
                    }
                });
            }
            Message::FilePinsMoved(moved) => {
                if moved.is_empty() {
                    return Task::none();
                }
                return self.edit_favorites(|favorites| {
                    for (expected, target) in moved {
                        if let Some(Favorite::PinnedFile { path, .. }) = favorites
                            .iter_mut()
                            .find(|candidate| candidate.same_file_pin(&expected))
                        {
                            *path = target.into_os_string();
                        }
                    }
                });
            }
            Message::RemoveFilePin(favorite) => {
                let dismiss = self.update(Message::DialogCancel);
                let remove = self.edit_favorites(|favorites| {
                    favorites.retain(|candidate| !candidate.same_file_pin(&favorite));
                });
                return Task::batch([dismiss, remove]);
            }
            Message::AddToSidebar(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let Some(tab) = self.tab_model.data::<Tab>(entity) else {
                    return Task::none();
                };
                let favorites = tab
                    .selected_items()
                    .filter_map(|item| match &item.location_opt {
                        Some(Location::Path(path)) if !item.metadata.is_dir() => {
                            let identity = item
                                .metadata
                                .path_entry_metadata()
                                .and_then(|entry| FilePinIdentity::observe(path, entry));
                            Some(Favorite::PinnedFile {
                                path: path.clone().into_os_string(),
                                name: None,
                                identity,
                            })
                        }
                        Some(Location::Path(path)) => Some(Favorite::from_path(path.clone())),
                        Some(Location::Network(uri, name, Some(path))) => {
                            Favorite::from_network_location(uri, name, path.clone())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                return self.add_favorites(favorites);
            }
            Message::PinContainingFolder(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let Some(parent) = self
                    .tab_model
                    .data::<Tab>(entity)
                    .and_then(Tab::selected_local_parent)
                else {
                    return Task::none();
                };
                return self.add_favorites([Favorite::from_path(parent.to_path_buf())]);
            }
            Message::AppTheme(app_theme) => {
                config_set!(app_theme, app_theme);
                return self.update_config();
            }
            Message::Compress(entity_opt) => {
                let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                if let Some(current_path) = paths.first()
                    && let Some(destination) = current_path.parent().zip(current_path.file_stem())
                {
                    let to = destination.0.to_path_buf();
                    let name = destination.1.to_str().unwrap_or_default().to_string();
                    let archive_type = ArchiveType::default();
                    return self.push_dialog(
                        DialogPage::Compress {
                            paths,
                            to,
                            name,
                            archive_type,
                            password: None,
                        },
                        Some(self.dialog_text_input.clone()),
                    );
                }
            }
            Message::Config(config) => {
                if config != self.config {
                    log::info!("update config");
                    // Show details and military time are preserved for existing instances
                    let show_details = self.config.show_details;
                    let military_time = self.config.tab.military_time;
                    self.config = config;
                    self.config.show_details = show_details;
                    self.config.tab.military_time = military_time;
                    return self.update_config();
                }
            }
            Message::Copy(entity_opt) => {
                self.cut_source_guards.clear();
                if let Some(entity) = entity_opt
                    && let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                {
                    tab.refresh_cut(&[]);
                }
                let paths = self.selected_paths(entity_opt);
                self.clipboard_cache = ClipboardCache::Files(ClipboardPaste {
                    paths: paths.map(|p| p.to_path_buf()).collect(),
                    kind: ClipboardKind::Copy,
                });
                let contents =
                    ClipboardCopy::new(ClipboardKind::Copy, self.selected_paths(entity_opt));
                return clipboard::write_data(contents);
            }
            Message::CopyPath(entity_opt) => {
                let paths = self.selected_paths(entity_opt);
                let path_strings: Vec<String> =
                    paths.into_iter().map(|p| p.display().to_string()).collect();
                let text = path_strings.join("\n");
                return clipboard::write(text);
            }
            Message::CopyTo(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let selected_paths = self.selected_paths(Some(entity)).collect::<Vec<_>>();
                let guards = self.selected_source_guards(entity, &selected_paths);
                let task = self.copy_to(&selected_paths);
                self.file_dialog_source_guards = guards;
                return task;
            }
            Message::CopyToResult(id, result) => {
                if id != self.destination_dialog_id || self.file_dialog_opt.is_none() {
                    return Task::none();
                }
                let guards = std::mem::take(&mut self.file_dialog_source_guards);
                match result {
                    DialogResult::Cancel => {}
                    DialogResult::Open(selected_paths) => {
                        let mut file_paths = None;
                        if let Some(file_dialog) = &self.file_dialog_opt
                            && let Some(window) = self.windows.remove(&file_dialog.window_id())
                            && let WindowKind::FileDialog(paths) = window.kind
                        {
                            file_paths = paths;
                        }
                        if let Some(file_paths) = file_paths
                            && !selected_paths.is_empty()
                        {
                            self.file_dialog_opt = None;
                            return self.operation_guarded(
                                Operation::Copy {
                                    paths: file_paths.to_vec(),
                                    to: selected_paths[0].clone(),
                                },
                                guards,
                                None,
                            );
                        }
                    }
                }
                self.file_dialog_opt = None;
            }
            Message::Cut(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                self.set_cut(Some(entity));
                let paths = self.selected_paths(Some(entity)).collect::<Vec<_>>();
                self.cut_source_guards = self.selected_source_guards(entity, &paths);
                self.clipboard_cache = ClipboardCache::Files(ClipboardPaste {
                    paths: paths.clone(),
                    kind: ClipboardKind::Cut { is_dnd: false },
                });
                let contents = ClipboardCopy::new(ClipboardKind::Cut { is_dnd: false }, paths);
                return clipboard::write_data(contents);
            }
            Message::CloseToast(id) => {
                self.toasts.remove(id);
            }
            Message::CosmicSettings(arg) => {
                //TODO: use special settings URL scheme instead?
                let mut command = process::Command::new("cosmic-settings");
                command.arg(arg);
                match spawn_detached(&mut command) {
                    Ok(()) => {}
                    Err(err) => {
                        log::warn!("failed to run cosmic-settings {arg}: {err}");
                    }
                }
            }
            Message::Delete(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    if tab.location.is_trash() {
                        if let Some(items) = tab.items_opt() {
                            let mut trash_items = Vec::new();
                            for item in items {
                                if item.state.selected {
                                    if let ItemMetadata::Trash { entry, .. } = &item.metadata {
                                        trash_items.push(entry.clone());
                                    } else {
                                        //TODO: error on trying to permanently delete non-trash file?
                                    }
                                }
                            }
                            if !trash_items.is_empty() {
                                return self.update(Message::DialogPush(
                                    DialogPage::DeleteTrash { items: trash_items },
                                    Some(DELETE_TRASH_BUTTON_ID.clone()),
                                ));
                            }
                        }
                    } else {
                        let paths = self.selected_paths(Some(entity)).collect::<Vec<_>>();
                        if !paths.is_empty() {
                            let guards = self.selected_source_guards(entity, &paths);
                            return self.operation_guarded(
                                Operation::Delete { paths },
                                guards,
                                None,
                            );
                        }
                    }
                }
            }
            Message::DesktopConfig(config) => {
                if config != self.config.desktop {
                    config_set!(desktop, config);
                    return self.update_desktop();
                }
            }
            Message::DesktopViewOptions => {
                let mut settings = window::Settings {
                    decorations: true,
                    min_size: Some(Size::new(360.0, 180.0)),
                    resizable: true,
                    size: Size::new(480.0, 444.0),
                    transparent: true,
                    ..Default::default()
                };

                #[cfg(target_os = "linux")]
                {
                    // Use the dialog ID to make it float
                    settings.platform_specific.application_id =
                        "com.system76.CosmicFilesDialog".to_string();
                }

                let (id, command) = window::open(settings);
                self.windows
                    .insert(id, Window::new(WindowKind::DesktopViewOptions));
                return command.map(|_id| cosmic::action::none());
            }
            Message::DesktopDialogs(show) => {
                if matches!(self.mode, Mode::Desktop) {
                    if show {
                        //TODO: would it be better to make this a layer surface?
                        let mut settings = window::Settings {
                            decorations: false,
                            level: window::Level::AlwaysOnTop,
                            max_size: Some(Size::new(1280.0, 640.0)),
                            min_size: Some(Size::new(320.0, 180.0)),
                            position: window::Position::Centered,
                            resizable: false,
                            size: Size::new(640.0, 320.0),
                            transparent: true,
                            ..Default::default()
                        };

                        #[cfg(target_os = "linux")]
                        {
                            // Use the dialog ID to make it float
                            settings.platform_specific.application_id =
                                "com.system76.CosmicFilesDialog".to_string();
                        }

                        let (id, command) = window::open(settings);
                        self.windows
                            .insert(id, Window::new(WindowKind::Dialogs(widget::Id::unique())));
                        return command.map(|_id| cosmic::Action::None);
                    }

                    let tasks = self
                        .windows
                        .iter()
                        .filter(|(_, window)| matches!(window.kind, WindowKind::Dialogs(_)))
                        .map(|(id, _)| window::close(*id));
                    return Task::batch(tasks);
                }
            }
            Message::DialogCancel => {
                if let Some((_page, task)) = self.dialog_pages.pop_front() {
                    return task;
                }
            }
            Message::DialogComplete => {
                if let Some((dialog_page, task)) = self.dialog_pages.pop_front() {
                    let mut tasks = vec![task];
                    match dialog_page {
                        DialogPage::Compress {
                            paths,
                            to,
                            name,
                            archive_type,
                            password,
                        } => {
                            let extension = archive_type.extension();
                            let name = format!("{name}{extension}");
                            let to = to.join(name);
                            tasks.push(self.operation(Operation::Compress {
                                paths: paths.into_vec(),
                                to,
                                archive_type,
                                password,
                            }));
                        }
                        DialogPage::EmptyTrash => {
                            tasks.push(self.operation(Operation::EmptyTrash));
                        }
                        DialogPage::FailedOperation(id) => {
                            log::warn!("TODO: retry operation {id}");
                        }
                        DialogPage::FailedOperations(_ids) => {
                            log::warn!("TODO: retry operations");
                        }
                        DialogPage::ExtractPassword { id, password } => {
                            let (operation, _, _err) = self.failed_operations.get(&id).unwrap();
                            let new_op = match &operation {
                                Operation::Extract { to, paths, .. } => Operation::Extract {
                                    to: to.clone(),
                                    paths: paths.clone(),
                                    password: Some(password),
                                },
                                _ => unreachable!(),
                            };
                            tasks.push(self.operation(new_op));
                        }
                        DialogPage::MountError {
                            mounter_key,
                            item,
                            error: _,
                        } => {
                            if let Some(mounter) = MOUNTERS.get(&mounter_key) {
                                tasks.push(mounter.mount(item).map(|()| cosmic::action::none()));
                            }
                        }
                        DialogPage::NetworkAuth {
                            mounter_key: _,
                            uri: _,
                            auth,
                            auth_tx,
                        } => {
                            tasks.push(Task::future(async move {
                                auth_tx.send(auth).await.unwrap();
                                cosmic::action::none()
                            }));
                        }
                        DialogPage::NetworkError {
                            mounter_key: _,
                            uri,
                            error: _,
                        } => {
                            //TODO: re-use mounter_key?
                            tasks.push(self.update(Message::NetworkDriveInput(uri)));
                            tasks.push(self.update(Message::NetworkDriveSubmit));
                        }
                        DialogPage::NewItem { parent, name, dir } => {
                            let path = parent.join(name);
                            tasks.push(self.operation(if dir {
                                Operation::NewFolder { path }
                            } else {
                                Operation::NewFile { path }
                            }));
                        }
                        DialogPage::RunContextAction { action, paths } => {
                            context_action::run(&self.config.context_actions, action, &paths);
                        }
                        DialogPage::OpenWith {
                            path,
                            mime,
                            selected,
                            search_app_name,
                            ..
                        } => {
                            let mut available_apps =
                                self.mime_app_cache.get_apps_for_mime(&mime, true);
                            available_apps.retain(|(app, _)| {
                                app.name
                                    .to_lowercase()
                                    .trim()
                                    .contains(search_app_name.to_lowercase().as_str().trim())
                            });

                            if let Some((app, _)) = available_apps.get(selected) {
                                if let Some(mut command) =
                                    app.command(&[&path]).and_then(|v| v.into_iter().next())
                                {
                                    match spawn_detached(&mut command) {
                                        Ok(()) => {
                                            if self.config.show_recents {
                                                let _ = recently_used_xbel::update_recently_used(
                                                    &path,
                                                    Self::APP_ID.to_string(),
                                                    "cosmic-files".to_string(),
                                                    None,
                                                );
                                            }
                                        }
                                        Err(err) => {
                                            log::warn!(
                                                "failed to open {} with {:?}: {}",
                                                path.display(),
                                                app.id,
                                                err
                                            );
                                        }
                                    }
                                } else {
                                    log::warn!(
                                        "failed to open {} with {:?}: failed to get command",
                                        path.display(),
                                        app.id
                                    );
                                }
                            }
                        }
                        DialogPage::PermanentlyDelete { paths, guards } => {
                            tasks.push(self.operation_guarded(
                                Operation::PermanentlyDelete { paths },
                                guards,
                                None,
                            ));
                        }
                        DialogPage::PaneTransfer {
                            paths,
                            guards,
                            destination,
                            move_files,
                            ..
                        } => {
                            let operation = if move_files {
                                Operation::Move {
                                    paths,
                                    to: destination.clone(),
                                    cross_device_copy: false,
                                }
                            } else {
                                Operation::Copy {
                                    paths,
                                    to: destination.clone(),
                                }
                            };
                            tasks.push(self.operation_guarded(
                                operation,
                                guards,
                                Some(destination),
                            ));
                        }
                        DialogPage::TransferError(_) => {}
                        DialogPage::DeleteTrash { items } => {
                            tasks.push(self.operation(Operation::DeleteTrash { items }));
                        }
                        DialogPage::ChangeSidebarLabel { favorite, label } => {
                            tasks.push(self.edit_favorites(|favorites| {
                                if let Some(entry) =
                                    favorites.iter_mut().find(|entry| **entry == favorite)
                                {
                                    *entry = entry.with_label(label.trim());
                                }
                            }));
                        }
                        DialogPage::SavedSearch(editor) => {
                            if editor.valid() {
                                tasks.push(Self::save_search_changes(move || editor.save()));
                            }
                        }
                        DialogPage::RenameItem {
                            from, parent, name, ..
                        } => {
                            let to = parent.join(name);
                            tasks.push(self.operation(Operation::Rename { from, to }));
                        }
                        DialogPage::Replace { .. } => {
                            log::warn!("replace dialog should be completed with replace result");
                        }
                        DialogPage::SetExecutableAndLaunch { path } => {
                            tasks.push(self.operation(Operation::SetExecutableAndLaunch { path }));
                        }
                        DialogPage::FavoritePathError { entity, path } => {
                            if let Some(favorite) = self.nav_model.data::<Favorite>(entity).cloned()
                                && favorite.path_opt().as_ref() == Some(&path)
                            {
                                tasks.push(self.edit_favorites(|favorites| {
                                    favorites.retain(|entry| entry != &favorite)
                                }));
                            }
                        }
                        DialogPage::FilePinUnavailable(favorite) => {
                            tasks.push(self.select_file_for_pin(favorite));
                        }
                    }
                    return Task::batch(tasks);
                }
            }
            Message::DialogPush(dialog_page, focused_id) => {
                return self.push_dialog(dialog_page, focused_id);
            }
            Message::DialogUpdate(dialog_page) => {
                self.dialog_pages.update_front(dialog_page);
            }
            Message::DialogUpdateComplete(dialog_page) => {
                return Task::batch([
                    self.update(Message::DialogUpdate(dialog_page)),
                    self.update(Message::DialogComplete),
                ]);
            }
            Message::ExtractHere(entity_opt) => {
                let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                if let Some(destination) = paths
                    .first()
                    .and_then(|first| first.parent())
                    .map(Path::to_path_buf)
                {
                    return self.operation(Operation::Extract {
                        paths,
                        to: destination,
                        password: None,
                    });
                }
            }
            Message::ExtractTo(entity_opt) => {
                let selected_paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.extract_to(&selected_paths);
            }
            Message::ExtractToResult(id, result) => {
                if id != self.destination_dialog_id || self.file_dialog_opt.is_none() {
                    return Task::none();
                }
                match result {
                    DialogResult::Cancel => {}
                    DialogResult::Open(selected_paths) => {
                        let mut archive_paths = None;
                        if let Some(file_dialog) = &self.file_dialog_opt
                            && let Some(window) = self.windows.remove(&file_dialog.window_id())
                            && let WindowKind::FileDialog(paths) = window.kind
                        {
                            archive_paths = paths;
                        }
                        if let Some(archive_paths) = archive_paths
                            && !selected_paths.is_empty()
                        {
                            self.file_dialog_opt = None;
                            return self.operation(Operation::Extract {
                                paths: archive_paths,
                                to: selected_paths[0].clone(),
                                password: None,
                            });
                        }
                    }
                }
                self.file_dialog_opt = None;
            }
            Message::FileDialogMessage(dialog_message) => {
                if let Some(dialog) = &mut self.file_dialog_opt {
                    return dialog.update(dialog_message);
                }
            }
            Message::Key(window_id, modifiers, key, physical_key, text) => {
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                let in_surface_ids = self.surface_ids.values().any(|id| *id == window_id);
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                let in_surface_ids = false;
                if self.core.main_window_id() == Some(window_id) || in_surface_ids {
                    let entity = self.tab_model.active();
                    if self.dialog_pages.front().is_some() {
                        return Task::none();
                    }
                    let inspection_open = self.uses_compact_details()
                        || self
                            .tab_model
                            .active_data::<Tab>()
                            .is_some_and(|tab| tab.gallery);
                    for (key_bind, action) in &self.key_binds {
                        if key_bind.matches(modifiers, &key, Some(&physical_key)) {
                            if inspection_open
                                && !matches!(
                                    action,
                                    Action::Preview
                                        | Action::Gallery
                                        | Action::ItemUp
                                        | Action::ItemDown
                                        | Action::ItemLeft
                                        | Action::ItemRight
                                )
                            {
                                return Task::none();
                            }
                            return self.update(action.message(Some(entity)));
                        }
                    }

                    // Uncaptured keys with only shift modifiers go to the search or location box
                    if !inspection_open
                        && matches!(self.mode, Mode::App)
                        && !modifiers.logo()
                        && !modifiers.control()
                        && !modifiers.alt()
                        && matches!(key, Key::Character(_))
                        && let Some(text) = text
                    {
                        match self.config.type_to_search {
                            TypeToSearch::Recursive => {
                                let mut term = self.search_get().unwrap_or_default().to_string();
                                term.push_str(&text);
                                return self.search_set_active(Some(term));
                            }
                            TypeToSearch::EnterPath => {
                                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                                    let location = tab
                                        .edit_location
                                        .as_ref()
                                        .map_or_else(|| &tab.location, |x| &x.location);
                                    // Try to add text to end of location
                                    if let Location::Network(uri, ..) = location {
                                        let mut uri_string = uri.clone();
                                        uri_string.push_str(&text);
                                        tab.edit_location =
                                            Some(location.with_uri(uri_string).into());
                                    } else if let Some(path) = location.path_opt() {
                                        let mut path_string = path.to_string_lossy().into_owned();
                                        path_string.push_str(&text);
                                        tab.edit_location =
                                            Some(location.with_path(path_string.into()).into());
                                    }
                                }
                            }
                            TypeToSearch::SelectByPrefix => {
                                // Reset buffer if timeout elapsed
                                if let Some(last_key) = self.type_select_last_key
                                    && last_key.elapsed() >= tab::TYPE_SELECT_TIMEOUT
                                {
                                    self.type_select_prefix.clear();
                                }

                                // Accumulate character and select
                                self.type_select_prefix.push_str(&text.to_lowercase());
                                self.type_select_last_key = Some(Instant::now());

                                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                                    tab.select_by_prefix(&self.type_select_prefix);
                                    if let Some(offset) = tab.select_focus_scroll() {
                                        return scrollable::scroll_to(
                                            tab.scrollable_id.clone(),
                                            AbsoluteOffset {
                                                x: Some(offset.x),
                                                y: Some(offset.y),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Message::MaybeExit => {
                if self.core.main_window_id().is_none() && self.pending_operations.is_empty() {
                    // Exit if window is closed and there are no pending operations
                    process::exit(0);
                }
            }
            Message::LaunchUrl(url) => match open::that_detached(&url) {
                Ok(()) => {}
                Err(err) => {
                    log::warn!("failed to open {url:?}: {err}");
                }
            },
            Message::ModifiersChanged(window_id, modifiers) => {
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                let in_surface_ids = self.surface_ids.values().any(|id| *id == window_id);
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                let in_surface_ids = false;
                if self.core.main_window_id() == Some(window_id) || in_surface_ids {
                    self.modifiers = modifiers;
                }
                if let Some(window) = self.windows.get_mut(&window_id) {
                    window.modifiers = modifiers;
                }
            }
            Message::MounterItems(mounter_key, mounter_items) => {
                // Check for unmounted folders
                let mut unmounted = Vec::new();
                if let Some(old_items) = self.mounter_items.get(&mounter_key) {
                    for old_item in old_items {
                        if let Some(old_path) = old_item.path()
                            && old_item.is_mounted()
                        {
                            let mut still_mounted = false;
                            for item in &mounter_items {
                                if let Some(path) = item.path()
                                    && path == old_path
                                    && item.is_mounted()
                                {
                                    still_mounted = true;
                                    break;
                                }
                            }
                            if !still_mounted {
                                unmounted.push(old_path);
                            }
                        }
                    }
                }

                // Go back to home in any tabs that were unmounted
                let mut commands = Vec::new();
                {
                    let home_location = Location::Path(home_dir());
                    let entities: Box<[_]> = self.tab_model.iter().collect();
                    for entity in entities {
                        let title_opt = self.tab_model.data_mut::<Tab>(entity).and_then(|tab| {
                            unmounted
                                .iter()
                                .any(|unmounted| {
                                    tab.location
                                        .path_opt()
                                        .is_some_and(|location| location.starts_with(unmounted))
                                })
                                .then(|| {
                                    tab.change_location(&home_location, None);
                                    tab.title()
                                })
                        });
                        if let Some(title) = title_opt {
                            self.tab_model.text_set(entity, title);
                            commands.push(self.update_tab(entity, home_location.clone(), None));
                        }
                    }
                    if !commands.is_empty() {
                        commands.push(self.update_title());
                        commands.push(self.update_watcher());
                    }
                }

                // Insert new items
                self.mounter_items.insert(mounter_key, mounter_items);

                // Update nav bar
                //TODO: this could change favorites IDs while they are in use
                commands.push(self.refresh_sidebar(true));

                // Update desktop tabs
                commands.push(self.update_desktop());

                return Task::batch(commands);
            }
            Message::MountResult(mounter_key, item, res) => match res {
                Ok(true) => {
                    log::info!("connected to {item:?}");
                    // Automatically navigate to the mounted location
                    if let Some(path) = item.path() {
                        let location = if item.is_remote() {
                            Location::Network(item.uri(), item.name(), Some(path))
                        } else {
                            Location::Path(path)
                        };
                        let message = Message::TabMessage(None, tab::Message::Location(location));
                        return self.update(message);
                    }
                }
                Ok(false) => {
                    log::info!("cancelled connection to {item:?}");
                }
                Err(error) => {
                    log::warn!("failed to connect to {item:?}: {error}");
                    return self.push_dialog(
                        DialogPage::MountError {
                            mounter_key,
                            item,
                            error,
                        },
                        Some(MOUNT_ERROR_TRY_AGAIN_BUTTON_ID.clone()),
                    );
                }
            },
            Message::Mouse(window_id, _button) => {
                // Close context menu when clicking outside.
                if self.core.main_window_id() == Some(window_id) {
                    return Task::none();
                }
            }
            Message::MoveTo(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let selected_paths = self.selected_paths(Some(entity)).collect::<Vec<_>>();
                let guards = self.selected_source_guards(entity, &selected_paths);
                let task = self.move_to(&selected_paths);
                self.file_dialog_source_guards = guards;
                return task;
            }
            Message::MoveToResult(id, result) => {
                if id != self.destination_dialog_id || self.file_dialog_opt.is_none() {
                    return Task::none();
                }
                let guards = std::mem::take(&mut self.file_dialog_source_guards);
                match result {
                    DialogResult::Cancel => {}
                    DialogResult::Open(selected_paths) => {
                        let mut file_paths = None;
                        if let Some(file_dialog) = &self.file_dialog_opt
                            && let Some(window) = self.windows.remove(&file_dialog.window_id())
                            && let WindowKind::FileDialog(paths) = window.kind
                        {
                            file_paths = paths;
                        }
                        if let Some(file_paths) = file_paths
                            && !selected_paths.is_empty()
                        {
                            self.file_dialog_opt = None;
                            return self.operation_guarded(
                                Operation::Move {
                                    paths: file_paths.to_vec(),
                                    to: selected_paths[0].clone(),
                                    cross_device_copy: false,
                                },
                                guards,
                                None,
                            );
                        }
                    }
                }
                self.file_dialog_opt = None;
            }
            Message::NetworkAuth(mounter_key, uri, auth, auth_tx) => {
                return self.push_dialog(
                    DialogPage::NetworkAuth {
                        mounter_key,
                        uri,
                        auth,
                        auth_tx,
                    },
                    Some(self.dialog_text_input.clone()),
                );
            }
            Message::NetworkDriveInput(input) => {
                self.network_drive_input = input;
            }
            Message::NetworkDriveSubmit => {
                //TODO: know which mounter to use for network drives
                if let Some((mounter_key, mounter)) = MOUNTERS.iter().next() {
                    self.network_drive_connecting =
                        Some((*mounter_key, self.network_drive_input.clone()));
                    return mounter
                        .network_drive(self.network_drive_input.clone())
                        .map(|_| cosmic::action::none());
                }
                log::warn!(
                    "no mounter found for connecting to {:?}",
                    self.network_drive_input
                );
            }
            Message::NetworkResult(mounter_key, uri, res) => {
                if self
                    .network_drive_connecting
                    .as_ref()
                    .is_some_and(|(m, u)| *m == mounter_key && *u == uri)
                {
                    self.network_drive_connecting = None;
                }
                match res {
                    Ok(true) => {
                        log::info!("connected to {uri:?}");
                        if matches!(self.context_page, ContextPage::NetworkDrive) {
                            self.set_show_context(false);
                        }
                    }
                    Ok(false) => {
                        log::info!("cancelled connection to {uri:?}");
                    }
                    Err(error) => {
                        log::warn!("failed to connect to {uri:?}: {error}");
                        return self.dialog_pages.push_back(DialogPage::NetworkError {
                            mounter_key,
                            uri,
                            error,
                        });
                    }
                }
            }
            Message::NewItem(entity_opt, dir) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(parent) = self
                    .resolved_tab(entity)
                    .and_then(|tab| tab.location.path_opt())
                    .cloned()
                {
                    return Task::batch([
                        self.dialog_pages.push_back(DialogPage::NewItem {
                            parent,
                            name: String::new(),
                            dir,
                        }),
                        widget::text_input::focus(self.dialog_text_input.clone()),
                    ]);
                }
            }
            #[cfg(feature = "notify")]
            Message::Notification(notification) => {
                self.notification_opt = Some(notification);
            }
            Message::NotifyEvents(events) => {
                log::debug!("{events:?}");
                let mut commands = Vec::new();
                let mut needs_reload = Vec::new();
                let entities: Box<[_]> = self.tab_model.iter().collect();
                for entity in entities {
                    if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                        && let Some(path) = tab.location.path_opt()
                    {
                        match watcher_metadata_paths(&events, path) {
                            Some(paths) if !paths.is_empty() => {
                                commands.push(tab.refresh_metadata(paths).map(move |message| {
                                    cosmic::action::app(Message::TabMessage(Some(entity), message))
                                }));
                            }
                            Some(_) => {}
                            None => needs_reload.push((entity, tab.location.clone())),
                        }
                    }
                }
                commands.extend(
                    needs_reload
                        .into_iter()
                        .map(|(entity, location)| self.update_tab(entity, location, None)),
                );
                return Task::batch(commands);
            }
            Message::FavoriteType(path, id, is_dir) => {
                if self.sidebar_storage.record(&path, id, is_dir) {
                    self.update_nav_model();
                }
            }
            Message::TrashIcon(id, empty) => {
                if self.trash_icon_requests.complete(id) && self.trash_is_empty != empty {
                    self.trash_is_empty = empty;
                    self.update_nav_model();
                }
            }
            Message::WatcherUpdated(mut watcher_wrapper, paths) => {
                if let Some(watcher) = watcher_wrapper.watcher_opt.take() {
                    self.watcher_opt = Some((watcher, paths));
                    return self.update_watcher();
                }
            }
            Message::NotifyWatcher(mut watcher_wrapper) => match watcher_wrapper.watcher_opt.take()
            {
                Some(watcher) => {
                    self.watcher_opt = Some((watcher, FxHashSet::default()));
                    return self.update_watcher();
                }
                None => {
                    log::warn!("message did not contain notify watcher");
                }
            },
            Message::OpenTerminal(entity_opt) => {
                if let Some(terminal) = self.mime_app_cache.terminal() {
                    let mut paths = Box::from([]);
                    let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                    if let Some(tab) = self.resolved_tab(entity)
                        && let Some(path) = tab.location.path_opt()
                    {
                        if let Some(items) = tab.items_opt() {
                            paths = items
                                .iter()
                                .filter_map(|item| {
                                    if item.state.selected {
                                        item.path_opt()
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                        }
                        if paths.is_empty() {
                            paths = Box::from([path]);
                        }
                    }
                    for path in paths {
                        if let Some(mut command) = terminal
                            .command::<&str>(&[])
                            .and_then(|v| v.into_iter().next())
                        {
                            command.current_dir(path);
                            if let Err(err) = spawn_detached(&mut command) {
                                log::warn!(
                                    "failed to open {} with terminal {:?}: {}",
                                    path.display(),
                                    terminal.id,
                                    err
                                );
                            }
                        } else {
                            log::warn!("failed to get command for {:?}", terminal.id);
                        }
                    }
                }
            }
            Message::OpenInNewTab(entity_opt) => {
                return self.open_selected_directories(entity_opt, false);
            }
            Message::OpenInNewWindow(entity_opt) => {
                return self.open_selected_directories(entity_opt, true);
            }
            Message::OpenSelectedDirectories(entity, location, paths, window) => {
                if self
                    .tab_model
                    .data::<Tab>(entity)
                    .is_some_and(|tab| tab.location == location)
                {
                    return self.open_directory_paths(paths, window);
                }
            }
            Message::OpenItemLocation(entity_opt) => {
                let selected_paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return Task::batch(selected_paths.into_iter().filter_map(|path| {
                    path.parent()
                        .map(Path::to_path_buf)
                        .map(|parent| self.open_tab(Location::Path(parent), true, Some(vec![path])))
                }));
            }
            Message::OpenContainingFolder(entity) => {
                if self.dialog_pages.front().is_none()
                    && !self.uses_compact_details()
                    && let Some(tab) = self.resolved_tab(entity)
                    && !tab.gallery
                    && tab.search_status().is_some()
                    && tab.selected_local_parent().is_some()
                {
                    return self.update(Message::OpenItemLocation(Some(entity)));
                }
            }
            Message::CloseCompactDetails => {
                if self.uses_compact_details() && self.dialog_pages.front().is_none() {
                    self.set_show_context(false);
                    return Task::batch([
                        self.focus_active_file(),
                        cosmic::task::message(Message::SetShowDetails(false)),
                    ]);
                }
            }
            Message::OpenWithBrowse => match self.dialog_pages.pop_front() {
                Some((
                    DialogPage::OpenWith {
                        mime,
                        store_opt: Some(app),
                        ..
                    },
                    task,
                )) => {
                    let url = format!("mime:///{mime}");
                    // TODO: Support multiple URLs
                    if let Some(mut command) =
                        app.command(&[&url]).and_then(|v| v.into_iter().next())
                    {
                        if let Err(err) = spawn_detached(&mut command) {
                            log::warn!("failed to open {:?} with {:?}: {}", url, app.id, err);
                        }
                    } else {
                        log::warn!(
                            "failed to open {:?} with {:?}: failed to get command",
                            url,
                            app.id
                        );
                    }
                    return task;
                }
                Some((dialog_page, task)) => {
                    log::warn!("tried to open with browse from the wrong dialog");
                    return Task::batch([task, self.dialog_pages.push_front(dialog_page)]);
                }
                None => {}
            },
            Message::OpenWithDialog(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    for item in items {
                        if !item.state.selected {
                            continue;
                        }
                        let Some(path) = item.path_opt() else {
                            continue;
                        };
                        return Task::batch([
                            self.push_dialog(
                                DialogPage::OpenWith {
                                    path: path.clone(),
                                    mime: item.mime.clone(),
                                    selected: 0,
                                    store_opt: "x-scheme-handler/mime"
                                        .parse::<mime_guess::Mime>()
                                        .ok()
                                        .and_then(|mime| {
                                            self.mime_app_cache.get(&mime).first().cloned()
                                        }),
                                    search_app_name: String::new(),
                                },
                                Some(CONFIRM_OPEN_WITH_BUTTON_ID.clone()),
                            ),
                            widget::text_input::focus(self.dialog_text_input.clone()),
                        ]);
                    }
                }
            }
            Message::OpenWithSelection(index) => {
                if let Some(DialogPage::OpenWith { selected, .. }) = self.dialog_pages.front_mut() {
                    *selected = index;
                }
            }
            Message::OpenWithSearchClear => {
                if let Some(DialogPage::OpenWith {
                    search_app_name, ..
                }) = self.dialog_pages.front_mut()
                {
                    *search_app_name = String::new();
                }
            }
            Message::Paste(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.resolved_tab(entity)
                    && let Some(path) = tab.location.path_opt()
                {
                    let to = path.clone();

                    // Use cached clipboard data if available (needed for Wayland popups)
                    match &self.clipboard_cache {
                        ClipboardCache::Files(contents) => {
                            if contents.paths.is_empty() {
                                return iced::Task::future(tokio::time::sleep(
                                    std::time::Duration::from_millis(300),
                                ))
                                .discard()
                                .chain(
                                    clipboard::read_data::<ClipboardPaste>().map(
                                        move |contents_opt| match contents_opt {
                                            Some(contents) => cosmic::action::app(
                                                Message::PasteContents(to.clone(), contents),
                                            ),
                                            None => {
                                                cosmic::action::app(Message::PasteImage(to.clone()))
                                            }
                                        },
                                    ),
                                );
                            }
                            return self
                                .update(Message::PasteContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Image(contents) => {
                            return self
                                .update(Message::PasteImageContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Video(contents) => {
                            return self
                                .update(Message::PasteVideoContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Text(contents) => {
                            return self
                                .update(Message::PasteTextContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Empty => {
                            // Cache is empty, try reading from clipboard directly
                            // (works when triggered from main window, e.g., Ctrl+V)
                            return clipboard::read_data::<ClipboardPaste>().map(
                                move |contents_opt| match contents_opt {
                                    Some(contents) => cosmic::action::app(Message::PasteContents(
                                        to.clone(),
                                        contents,
                                    )),
                                    None => cosmic::action::app(Message::PasteImage(to.clone())),
                                },
                            );
                        }
                    }
                }
            }
            Message::PasteContents(to, mut contents) => {
                contents.paths.retain(|p| *p != to);
                if !contents.paths.is_empty() {
                    return match contents.kind {
                        ClipboardKind::Copy => self.operation(Operation::Copy {
                            paths: contents.paths,
                            to,
                        }),
                        ClipboardKind::Cut { is_dnd } => {
                            let guards = self
                                .cut_source_guards
                                .iter()
                                .filter(|guard| {
                                    contents.paths.iter().any(|path| path == guard.path())
                                })
                                .cloned()
                                .collect();
                            self.operation_guarded(
                                Operation::Move {
                                    paths: contents.paths,
                                    to,
                                    cross_device_copy: is_dnd,
                                },
                                guards,
                                None,
                            )
                        }
                    };
                }
            }
            Message::PasteImage(to) => {
                return clipboard::read_data::<ClipboardPasteImage>().map(move |contents_opt| {
                    match contents_opt {
                        Some(contents) => {
                            cosmic::action::app(Message::PasteImageContents(to.clone(), contents))
                        }
                        // No image data in clipboard, try video data
                        None => cosmic::action::app(Message::PasteVideo(to.clone())),
                    }
                });
            }
            Message::PasteImageContents(to, contents) => {
                let Some(extension) = contents.extension() else {
                    log::warn!(
                        "Ignoring paste: unknown image MIME type {:?}",
                        contents.mime_type
                    );
                    return Task::none();
                };

                // Generate unique filename for the pasted image
                let base_name = format!("{}.{}", fl!("pasted-image"), extension);
                let base_path = to.join(&base_name);
                let final_path = copy_unique_path(&base_path, &to);

                // Write image data to file
                match fs::write(&final_path, &contents.data) {
                    Ok(_) => {
                        log::info!("Pasted image saved to {:?}", final_path);
                    }
                    Err(err) => {
                        log::error!("Failed to save pasted image: {}", err);
                    }
                }
            }
            Message::PasteVideo(to) => {
                return clipboard::read_data::<ClipboardPasteVideo>().map(move |contents_opt| {
                    match contents_opt {
                        Some(contents) => {
                            cosmic::action::app(Message::PasteVideoContents(to.clone(), contents))
                        }
                        // No video data in clipboard, try text data
                        None => cosmic::action::app(Message::PasteText(to.clone())),
                    }
                });
            }
            Message::PasteVideoContents(to, contents) => {
                let Some(extension) = contents.extension() else {
                    log::warn!(
                        "Ignoring paste: unknown video MIME type {:?}",
                        contents.mime_type
                    );
                    return Task::none();
                };

                // Generate unique filename for the pasted video
                let base_name = format!("{}.{}", fl!("pasted-video"), extension);
                let base_path = to.join(&base_name);
                let final_path = copy_unique_path(&base_path, &to);

                // Write video data to file
                match fs::write(&final_path, &contents.data) {
                    Ok(_) => {
                        log::info!("Pasted video saved to {:?}", final_path);
                    }
                    Err(err) => {
                        log::error!("Failed to save pasted video: {}", err);
                    }
                }
            }
            Message::PasteText(to) => {
                return clipboard::read_data::<ClipboardPasteText>().map(move |contents_opt| {
                    match contents_opt {
                        Some(contents) => {
                            cosmic::action::app(Message::PasteTextContents(to.clone(), contents))
                        }
                        None => cosmic::action::none(),
                    }
                });
            }
            Message::PasteTextContents(to, contents) => {
                // Generate unique filename for the pasted text
                let base_name = format!("{}.txt", fl!("pasted-text"));
                let base_path = to.join(&base_name);
                let final_path = copy_unique_path(&base_path, &to);

                // Write text data to file
                match fs::write(&final_path, &contents.data) {
                    Ok(_) => {
                        log::info!("Pasted text saved to {:?}", final_path);
                    }
                    Err(err) => {
                        log::error!("Failed to save pasted text: {}", err);
                    }
                }
            }
            Message::CheckClipboard => {
                // Check if clipboard has any paste-able content and cache it
                return clipboard::read_data::<ClipboardPaste>().map(|contents_opt| {
                    match contents_opt {
                        Some(contents) if contents.paths.is_empty() => cosmic::action::app(
                            Message::RetryCheckClipboard(ClipboardCache::Files(contents)),
                        ),
                        Some(contents) => cosmic::action::app(Message::ClipboardCached(
                            ClipboardCache::Files(contents),
                        )),
                        _ => cosmic::action::app(Message::CheckClipboardImage),
                    }
                });
            }
            Message::CheckClipboardImage => {
                return clipboard::read_data::<ClipboardPasteImage>().map(|contents_opt| {
                    match contents_opt {
                        Some(contents) => cosmic::action::app(Message::ClipboardCached(
                            ClipboardCache::Image(contents),
                        )),
                        None => cosmic::action::app(Message::CheckClipboardVideo),
                    }
                });
            }
            Message::CheckClipboardVideo => {
                return clipboard::read_data::<ClipboardPasteVideo>().map(|contents_opt| {
                    match contents_opt {
                        Some(contents) => cosmic::action::app(Message::ClipboardCached(
                            ClipboardCache::Video(contents),
                        )),
                        None => cosmic::action::app(Message::CheckClipboardText),
                    }
                });
            }
            Message::CheckClipboardText => {
                return clipboard::read_data::<ClipboardPasteText>().map(|contents_opt| {
                    cosmic::action::app(Message::ClipboardCached(match contents_opt {
                        Some(contents) => ClipboardCache::Text(contents),
                        None => ClipboardCache::Empty,
                    }))
                });
            }
            Message::RetryCheckClipboard(cache) => {
                let mut cmds = Vec::new();
                cmds.push(self.update(Message::ClipboardCached(cache)));

                cmds.push(
                    iced::Task::future(tokio::time::sleep(Duration::from_millis(300)))
                        .discard()
                        .chain(
                            clipboard::read_data::<ClipboardPaste>().map(|contents_opt| {
                                match contents_opt {
                                    Some(contents) if !contents.paths.is_empty() => {
                                        cosmic::action::app(Message::ClipboardCached(
                                            ClipboardCache::Files(contents),
                                        ))
                                    }
                                    _ => cosmic::action::app(Message::CheckClipboardImage),
                                }
                            }),
                        ),
                );
                return Task::batch(cmds);
            }
            Message::ClipboardCached(cache) => {
                self.clipboard_cache = cache;
            }
            Message::PendingCancel(id) => {
                if let Some((_, controller)) = self.pending_operations.get(&id) {
                    controller.cancel();
                    self.progress_operations.remove(&id);
                    return self.dialog_pages.discard_conflicts(Some(id));
                }
            }
            Message::PendingCancelAll => {
                for (id, (_, controller)) in &self.pending_operations {
                    controller.cancel();
                    self.progress_operations.remove(id);
                }
                return self.dialog_pages.discard_conflicts(None);
            }
            #[cfg(feature = "a11y")]
            Message::AnnounceOperations => {
                self.operation_announcement.publish();
            }
            Message::PendingComplete(id, op_sel) => {
                return self.handle_completed_operations(vec![(id, op_sel)]);
            }
            Message::PendingDismiss => {
                self.progress_operations.clear();
            }
            Message::PendingError(id, err) => {
                return self.handle_operation_errors(vec![(id, err)]);
            }
            Message::PendingResults(completed, errors) => {
                return Task::batch(vec![
                    self.handle_completed_operations(completed),
                    self.handle_operation_errors(errors),
                ]);
            }
            Message::PendingPause(id, pause) => {
                if let Some((_, controller)) = self.pending_operations.get(&id) {
                    if pause {
                        controller.pause();
                    } else {
                        controller.unpause();
                    }
                }
            }
            Message::PendingPauseAll(pause) => {
                for (_, controller) in self.pending_operations.values() {
                    if pause {
                        controller.pause();
                    } else {
                        controller.unpause();
                    }
                }
            }
            Message::PermanentlyDelete(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let paths: Box<[_]> = self.selected_paths(Some(entity)).collect();
                if !paths.is_empty() {
                    let guards = self.selected_source_guards(entity, &paths);
                    return self.push_dialog(
                        DialogPage::PermanentlyDelete { paths, guards },
                        Some(PERMANENT_DELETE_BUTTON_ID.clone()),
                    );
                }
            }
            Message::Preview(entity_opt) => {
                match self.mode {
                    Mode::App => {
                        let was_compact = self.uses_compact_details();
                        let show_details = !self.core.window.show_context
                            || !matches!(self.context_page, ContextPage::Preview(..));
                        self.context_page = ContextPage::Preview(None, PreviewKind::Selected);
                        self.set_show_context(show_details);
                        let focus = if was_compact && !show_details {
                            self.focus_active_file()
                        } else {
                            self.focus_compact_details()
                        };
                        return Task::batch([
                            focus,
                            cosmic::task::message(Message::SetShowDetails(show_details)),
                        ]);
                    }
                    Mode::Desktop => {
                        let preview_kind = {
                            let mut selected_paths = self.selected_paths(entity_opt);
                            match (selected_paths.next(), selected_paths.next()) {
                                (Some(_), Some(_)) => Some(PreviewKind::Selected),
                                (Some(path), None) => {
                                    Some(PreviewKind::Location(Location::Path(path)))
                                }
                                _ => None,
                            }
                        };

                        if let Some(preview_kind) = preview_kind {
                            let mut settings = window::Settings {
                                decorations: true,
                                min_size: Some(Size::new(360.0, 180.0)),
                                resizable: true,
                                size: Size::new(480.0, 600.0),
                                transparent: true,
                                ..Default::default()
                            };

                            #[cfg(target_os = "linux")]
                            {
                                // Use the dialog ID to make it float
                                settings.platform_specific.application_id =
                                    "com.system76.CosmicFilesDialog".to_string();
                            }

                            let (id, command) = window::open(settings);
                            self.windows.insert(
                                id,
                                Window::new(WindowKind::Preview(entity_opt, preview_kind)),
                            );
                            return Task::batch([
                                self.update_desktop(), // Force re-calculating of directory sizes
                                command.map(|_id| cosmic::action::none()),
                            ]);
                        }
                    }
                }
            }
            Message::RemoveFromRecents(entity_opt) => {
                let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.operation(Operation::RemoveFromRecents { paths });
            }
            Message::ReloadMimeAppCache => {
                self.mime_app_cache.reload();
            }
            Message::RescanRecents => {
                return self.rescan_recents();
            }
            Message::RescanTrash => {
                return Task::batch([
                    self.rescan_trash(),
                    self.update_desktop(),
                    self.refresh_trash_icon(),
                ]);
            }
            Message::Rename(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    let selected: Box<[_]> = items
                        .iter()
                        .filter_map(|item| {
                            if item.state.selected {
                                item.path_opt().cloned()
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !selected.is_empty() {
                        //TODO: batch rename
                        let mut last_name = String::new();
                        let tasks: Vec<_> = selected
                            .into_iter()
                            .filter_map(|path| {
                                let parent = path.parent()?.to_path_buf();
                                let name = path.file_name()?.to_str()?.to_string();
                                let dir = path.is_dir();
                                last_name = name.clone();
                                Some(self.dialog_pages.push_back(DialogPage::RenameItem {
                                    from: path,
                                    parent,
                                    name,
                                    dir,
                                }))
                            })
                            .collect();
                        let tasks = tasks.into_iter().chain([
                            widget::text_input::focus(self.dialog_text_input.clone()),
                            widget::text_input::select_until_last(
                                self.dialog_text_input.clone(),
                                &last_name,
                                '.',
                            ),
                        ]);
                        return Task::batch(tasks);
                    }
                }
            }
            Message::ReplaceScope(request, apply) => {
                if let Some(DialogPage::Replace {
                    request_id,
                    can_apply_to_remaining: true,
                    apply_to_all,
                    ..
                }) = self.dialog_pages.front_mut()
                    && *request_id == request
                {
                    *apply_to_all = apply;
                }
            }
            Message::ReplaceResult(request, replace_result) => {
                if matches!(self.dialog_pages.front(),
                    Some(DialogPage::Replace { request_id, .. }) if *request_id == request)
                    && let Some((DialogPage::Replace { tx, .. }, task)) =
                        self.dialog_pages.pop_front()
                {
                    return Task::batch([
                        task,
                        Task::future(async move {
                            let _ = tx.send(replace_result).await;
                            cosmic::action::none()
                        }),
                    ]);
                }
            }
            Message::RestoreFromTrash(entity_opt) => {
                let mut trash_items = Vec::new();
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    for item in items {
                        if item.state.selected {
                            if let ItemMetadata::Trash { entry, .. } = &item.metadata {
                                trash_items.push(entry.clone());
                            } else {
                                //TODO: error on trying to restore non-trash file?
                            }
                        }
                    }
                }
                if !trash_items.is_empty() {
                    return self.operation(Operation::Restore { items: trash_items });
                }
            }
            Message::ScrollTab(scroll_speed) => {
                let entity = self.tab_model.active();
                return self.update(Message::TabMessage(
                    Some(entity),
                    tab::Message::ScrollTab(f32::from(scroll_speed) / 10.0),
                ));
            }
            Message::SearchActivate => {
                let entity = self.tab_model.active();
                if self.pending_tab_locations.contains_key(&entity) {
                    return Task::none();
                }
                if self.search_get().is_some() {
                    self.search_focused = true;
                    return widget::text_input::focus(self.search_id.clone());
                }
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    let location = tab.location.clone();
                    return tab::capture_search_focus().map(move |focused| {
                        cosmic::action::app(Message::SearchActivateWithFocus(
                            entity,
                            location.clone(),
                            focused,
                        ))
                    });
                }
            }
            Message::SearchActivateWithFocus(entity, location, focused) => {
                if entity == self.tab_model.active()
                    && let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && tab.location == location
                    && tab.search_status().is_none()
                    && tab.location.search_scope().is_some()
                {
                    tab.remember_search_origin(focused);
                    return self.search_set(entity, Some(String::new()), None);
                }
            }
            Message::SearchClear => {
                self.search_composing = false;
                return self.search_set_active(None);
            }
            Message::SearchInput(input) => {
                let task = self.search_set_active(Some(input));
                if let Some(tab) = self.tab_model.active_data::<Tab>() {
                    tab.trace_search_input();
                }
                return task;
            }
            Message::SearchSubmit => {
                if !self.search_composing {
                    return self.update(Message::TabMessage(None, tab::Message::SearchSubmit));
                }
            }
            Message::SearchInputFocus(focused) => {
                self.search_focused = focused && self.search_get().is_some();
            }
            Message::SearchPreedit(window, active) => {
                if self.core.main_window_id() == Some(window) {
                    self.search_composing =
                        active && self.search_focused && self.search_get().is_some();
                }
            }
            Message::SetShowDetails(show_details) => {
                config_set!(show_details, show_details);
                return self.update_config();
            }
            Message::SetShowRecents(show_recents) => {
                config_set!(show_recents, show_recents);
                return self.update_config();
            }
            Message::SetTypeToSearch(type_to_search) => {
                config_set!(type_to_search, type_to_search);
                return self.update_config();
            }
            Message::SystemThemeModeChange => {
                return self.update_config();
            }
            Message::TabActivate(entity) | Message::PanePointerActivate(entity) => {
                let mut tasks = vec![];
                let previous = self.tab_model.active();
                if self.tab_model.data::<Tab>(entity).is_none() {
                    return Task::none();
                }
                if previous != entity {
                    self.search_focused = false;
                    self.search_composing = false;
                }
                if let Some(panes) = self.split_panes.as_mut() {
                    panes.activate(previous, entity);
                    if previous != entity {
                        self.type_select_prefix.clear();
                        self.type_select_last_key = None;
                        self.auto_scroll_speed = None;
                        if matches!(
                            self.context_page,
                            ContextPage::Preview(Some(_), PreviewKind::Selected)
                        ) {
                            self.context_page =
                                ContextPage::Preview(Some(entity), PreviewKind::Selected);
                        }
                        if !matches!(message, Message::PanePointerActivate(_)) {
                            tasks.push(task::widget(unfocus()));
                        }
                    }
                }

                // Activate new tab
                self.tab_model.activate(entity);
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    {
                        //Restore scroll
                        //TODO: why do scrollers with different IDs get the same scroll position?
                        let scroll = tab.scroll_opt.unwrap_or_default();
                        tasks.push(scrollable::scroll_to(
                            tab.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(scroll.x),
                                y: Some(scroll.y),
                            },
                        ));
                    }
                    self.activate_nav_model_location(&tab.location.clone());
                }
                tasks.push(self.resolve_pending_tab_location(entity));
                tasks.push(self.update_title());
                return Task::batch(tasks);
            }
            Message::TabNext => {
                let len = self.tab_model.len();
                let pos = (self
                    .tab_model
                    .position(self.tab_model.active())
                    .expect("should always be at least one tab open")
                    + 1)
                    // Wraparound to 0 if i + 1 > num of tabs
                    % len as u16;

                let entity = self.tab_model.entity_at(pos);
                if let Some(entity) = entity {
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::TabPrev => {
                let pos = self
                    .tab_model
                    .position(self.tab_model.active())
                    .expect("should always be at least one tab open")
                    .checked_sub(1)
                    // Subtraction underflow => last tab; i.e. it wraps around
                    .unwrap_or_else(|| (self.tab_model.len() as u16).saturating_sub(1));

                let entity = self.tab_model.entity_at(pos);
                if let Some(entity) = entity {
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::TabClose(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                return self.close_tab(entity, true);
            }
            Message::TabDiscard(entity) => return self.close_tab(entity, false),
            Message::TabConfig(config) => {
                if config != self.config.tab {
                    config_set!(tab, config);
                    return self.update_config();
                }
            }
            Message::ToggleFoldersFirst => {
                let mut config = self.config.tab;
                config.folders_first = !config.folders_first;
                return self.update(Message::TabConfig(config));
            }
            Message::ToggleShowHidden => {
                let mut config = self.config.tab;
                config.show_hidden = !config.show_hidden;
                return self.update(Message::TabConfig(config));
            }
            Message::TabMessage(entity_opt, tab_message) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if self.split_panes.is_some()
                    && entity != self.tab_model.active()
                    && matches!(tab_message, tab::Message::Drop(..))
                {
                    return Task::none();
                }
                if matches!(tab_message, tab::Message::Reload)
                    && self.pending_tab_locations.contains_key(&entity)
                {
                    return self.resolve_pending_tab_location(entity);
                }
                if matches!(
                    tab_message,
                    tab::Message::Drop(Some(_))
                        | tab::Message::DndEnter(_)
                        | tab::Message::DndHover(_)
                        | tab::Message::EmptyTrash
                        | tab::Message::ClearRecents
                ) && self.resolved_tab(entity).is_none()
                {
                    return Task::none();
                }
                // The context menu opens on right-button release, so refresh paste availability now
                let right_click = matches!(tab_message, tab::Message::RightClick(..));

                let tab_commands = match self.tab_model.data_mut::<Tab>(entity) {
                    Some(tab) => tab.update(tab_message, self.modifiers),
                    _ => Vec::new(),
                };

                let mut commands = Vec::new();
                if right_click {
                    commands.push(self.update(Message::CheckClipboard));
                }
                for tab_command in tab_commands {
                    match tab_command {
                        tab::Command::Action(action) => {
                            commands.push(self.update(action.message(Some(entity))));
                        }
                        tab::Command::AddNetworkDrive => {
                            self.context_page = ContextPage::NetworkDrive;
                            self.set_show_context(true);
                        }
                        tab::Command::AddToSidebar(path) => {
                            commands.push(self.add_favorites([Favorite::from_path(path)]));
                        }
                        tab::Command::AutoScroll(scroll_speed) => {
                            // converting an f32 to an i16 here by multiplying by 10 and casting to i16
                            // further resolution isn't necessary
                            if let Some(scroll_speed_float) = scroll_speed {
                                self.auto_scroll_speed = Some((scroll_speed_float * 10.0) as i16);
                            } else {
                                self.auto_scroll_speed = None;
                            }
                        }
                        tab::Command::ChangeLocation(tab_title, tab_path, selection_paths) => {
                            self.pending_tab_locations.remove(&entity);
                            if self.tab_model.active() == entity {
                                self.activate_nav_model_location(&tab_path);
                            }

                            self.tab_model.text_set(entity, tab_title);
                            // clear the prefix selection buffer when changing location
                            self.type_select_prefix.clear();
                            commands.push(Task::batch([
                                self.update_title(),
                                self.update_watcher(),
                                self.update_tab(entity, tab_path, selection_paths),
                            ]));
                        }
                        tab::Command::Surface(action) => {
                            // re-type the tab's surface action the way its messages are re-typed
                            let action = action
                                .map(move |message| Message::TabMessage(Some(entity), message));
                            commands.push(self.update(Message::Surface(action)));
                        }
                        tab::Command::Delete(paths) => commands.push(self.delete(paths)),
                        tab::Command::DropFiles(to, from) => {
                            commands.push(self.update(Message::PasteContents(to, from)));
                        }
                        tab::Command::ClearRecents => {
                            match recently_used_xbel::clear_recently_used() {
                                Ok(()) => {}
                                Err(err) => {
                                    log::warn!("failed to clear recents history: {}", err);
                                }
                            }
                        }
                        tab::Command::EmptyTrash => {
                            return self.push_dialog(
                                DialogPage::EmptyTrash,
                                Some(EMPTY_TRASH_BUTTON_ID.clone()),
                            );
                        }
                        #[cfg(feature = "desktop")]
                        tab::Command::ExecEntryAction(entry, action) => {
                            Self::exec_entry_action(&entry, action);
                        }
                        tab::Command::RunContextAction(action) => {
                            let paths: Box<[_]> = self.selected_paths(Some(entity)).collect();
                            if let Some(preset) = self.config.context_actions.get(action) {
                                if preset.confirm {
                                    commands.push(self.push_dialog(
                                        DialogPage::RunContextAction { action, paths },
                                        Some(CONFIRM_CONTEXT_ACTION_BUTTON_ID.clone()),
                                    ));
                                } else {
                                    context_action::run(
                                        &self.config.context_actions,
                                        action,
                                        &paths,
                                    );
                                }
                            } else {
                                log::warn!("invalid context action index `{action}`");
                            }
                        }
                        tab::Command::Iced(iced_command) => {
                            commands.push(iced_command.0.map(move |x| {
                                cosmic::action::app(Message::TabMessage(Some(entity), x))
                            }));
                        }
                        tab::Command::OpenFile(paths) => commands.push(self.open_file(&paths)),
                        tab::Command::OpenInNewTab(path) => {
                            commands.push(self.open_tab(Location::Path(path), false, None));
                        }
                        tab::Command::OpenInNewWindow(path) => match env::current_exe() {
                            Ok(exe) => match process::Command::new(&exe).arg(path).spawn() {
                                Ok(_child) => {}
                                Err(err) => {
                                    log::error!("failed to execute {}: {}", exe.display(), err);
                                }
                            },
                            Err(err) => {
                                log::error!("failed to get current executable path: {err}");
                            }
                        },
                        tab::Command::OpenTrash => {
                            //TODO: use handler for x-scheme-handler/trash and open trash:///
                            let mut command = process::Command::new("cosmic-files");
                            command.arg("--trash");
                            match spawn_detached(&mut command) {
                                Ok(()) => {}
                                Err(err) => {
                                    log::warn!("failed to run cosmic-files --trash: {err}");
                                }
                            }
                        }
                        tab::Command::Preview(kind) => {
                            self.context_page = ContextPage::Preview(Some(entity), kind);
                            self.set_show_context(true);
                            commands.push(self.focus_compact_details());
                        }
                        tab::Command::SetOpenWith(mime, id) => {
                            //TODO: this will block for a few ms, run in background?
                            self.mime_app_cache.set_default(mime, id);
                        }
                        tab::Command::SetPermissions(path, mode) => {
                            commands.push(self.operation(Operation::SetPermissions { path, mode }));
                        }
                        tab::Command::SetMultiplePermissions(permissions) => {
                            commands.push(
                                self.join_operations(
                                    permissions
                                        .into_iter()
                                        .map(|(path, mode)| Operation::SetPermissions {
                                            path,
                                            mode,
                                        })
                                        .collect(),
                                ),
                            );
                        }
                        tab::Command::WindowDrag => {
                            if let Some(window_id) = self.core.main_window_id() {
                                commands.push(window::drag(window_id));
                            }
                        }
                        tab::Command::WindowToggleMaximize => {
                            if let Some(window_id) = self.core.main_window_id() {
                                commands.push(window::toggle_maximize(window_id));
                            }
                        }
                        tab::Command::SetSort(location, heading_options, direction) => {
                            let default_sort = tab::SORT_OPTION_FALLBACK
                                .get(&location)
                                .copied()
                                .unwrap_or((HeadingOptions::Name, true));
                            let changed = if default_sort == (heading_options, direction) {
                                self.state.sort_names.remove(&location).is_some()
                            } else {
                                // force reordering of inserted values so new settings are not dropped in the truncation step
                                _ = self.state.sort_names.remove(&location);
                                _ = self
                                    .state
                                    .sort_names
                                    .insert(location, (heading_options, direction))
                                    .is_none_or(|old| old != (heading_options, direction));

                                const MAX_SORT_NAMES: usize = 999;
                                // TODO potentially configurable limit on max size?
                                if self.state.sort_names.len() > MAX_SORT_NAMES {
                                    // truncate is not a good fit because it drops the items at the end, which are newest...
                                    self.state.sort_names = self
                                        .state
                                        .sort_names
                                        .split_off(self.state.sort_names.len() - MAX_SORT_NAMES);
                                }

                                true
                            };

                            if !self.must_save_sort_names & changed {
                                self.must_save_sort_names = true;
                                return cosmic::Task::future(async move {
                                    tokio::time::sleep(Duration::from_secs(1)).await;
                                    cosmic::action::app(Message::SaveSortNames)
                                });
                            }
                        }
                    }
                }
                return Task::batch(commands);
            }
            Message::TabNew => {
                let active = self.tab_model.active();
                let location = match self.resolved_tab(active) {
                    Some(tab) => tab.location.clone(),
                    None => Location::Path(home_dir()),
                };
                return self.open_tab(location, true, None);
            }
            Message::TabReopen => {
                if !matches!(self.mode, Mode::App) {
                    return Task::none();
                }
                let Some(closed) = self.closed_tabs.pop() else {
                    return Task::none();
                };
                let title = closed.location.title();
                let (entity, task) = self.open_tab_entity(
                    closed.placeholder(),
                    true,
                    None,
                    widget::Id::unique(),
                    None,
                    Some(closed.view),
                    true,
                );
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    tab.location_title = title;
                }
                self.pending_tab_locations
                    .insert(entity, PendingTabLocation::Reopen(Box::new(closed)));
                self.type_select_prefix.clear();
                self.type_select_last_key = None;
                return Task::batch([
                    task,
                    self.update_title(),
                    self.resolve_pending_tab_location(entity),
                ]);
            }
            Message::TabRescan(entity, id, requested_location, scanned, selection_paths) => {
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    if requested_location == tab.location && tab.storage_scans.complete(id) {
                        let ScannedLocation {
                            location,
                            ancestors,
                            title,
                            parent,
                            items,
                            error,
                            directory_identity,
                        } = scanned;
                        let location_changed = tab.location != location;
                        let title_changed = tab.location_title != title;
                        if tab.reopened_sort_location.as_ref() == Some(&requested_location) {
                            tab.reopened_sort_location = Some(location.clone());
                        }
                        tab.apply_scan_location(location.clone(), ancestors, title);
                        tab.storage_error = error;
                        if directory_identity.is_some() || location_changed || error.is_none() {
                            tab.directory_identity = directory_identity;
                        }
                        tab.parent_item_opt = parent;
                        tab.set_items(items);
                        let location_str = location.to_string();
                        let sort = self
                            .state
                            .sort_names
                            .get(&location_str)
                            .or_else(|| SORT_OPTION_FALLBACK.get(&location_str))
                            .unwrap_or(&(HeadingOptions::Name, true));

                        if tab.reopened_sort_location.as_ref() != Some(&location) {
                            (tab.sort_name, tab.sort_direction) = *sort;
                        }

                        let mut tasks = Vec::with_capacity(2);

                        if let Some(selection_paths) = selection_paths {
                            tab.select_paths(selection_paths);

                            // Ensure selected path is scrolled to after redraw
                            tasks.push(Task::done(cosmic::action::app(Message::TabMessage(
                                Some(entity),
                                tab::Message::ScrollToFocused,
                            ))));
                        }
                        if let Some(id) = tab.take_search_return_focus()
                            && self.tab_model.active() == entity
                        {
                            tasks.push(task::widget(
                                iced::core::widget::operation::focusable::focus(id),
                            ));
                        }

                        tasks.push(clipboard::read_data::<ClipboardPaste>().map(|p| {
                            cosmic::action::app(Message::CutPaths(match p {
                                Some(s) => match s.kind {
                                    ClipboardKind::Copy => Vec::new(),
                                    ClipboardKind::Cut { .. } => s.paths,
                                },
                                None => Vec::new(),
                            }))
                        }));

                        if location_changed && self.tab_model.active() == entity {
                            self.activate_nav_model_location(&location);
                        }
                        if title_changed {
                            tasks.push(self.update_title());
                        }
                        if location_changed {
                            tasks.push(self.update_watcher());
                        }
                        return Task::batch(tasks);
                    }
                }
            }
            Message::TabView(entity_opt, view) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    if matches!(tab.mode, tab::Mode::Desktop) {
                        return Task::none();
                    }

                    tab.config.view = view;
                }
                let mut config = self.config.tab;
                config.view = view;
                return self.update(Message::TabConfig(config));
            }
            Message::CutPaths(paths) => {
                if let Some(tab) = self.tab_model.active_data_mut::<Tab>() {
                    tab.refresh_cut(&paths);
                }
            }
            Message::TimeConfigChange(time_config) => {
                self.config.tab.military_time = time_config.military_time;
                return self.update_config();
            }
            Message::ToggleContextPage(context_page) => {
                //TODO: ensure context menus are closed
                if self.context_page == context_page
                    || matches!(self.context_page, ContextPage::Preview(_, _))
                {
                    self.set_show_context(!self.core.window.show_context);
                } else {
                    self.set_show_context(true);
                }
                self.context_page = context_page;
                // Preview status is preserved across restarts
                if matches!(self.context_page, ContextPage::Preview(_, _)) {
                    return cosmic::task::message(cosmic::action::app(Message::SetShowDetails(
                        self.core.window.show_context,
                    )));
                }
            }
            Message::Undo(_id) => {
                // TODO: undo
            }
            Message::UndoTrash(id, recently_trashed) => {
                self.toasts.remove(id);

                let mut paths = Vec::with_capacity(recently_trashed.len());
                let icon_sizes = self.config.tab.icon_sizes;

                return cosmic::task::future(async move {
                    match tokio::task::spawn_blocking(move || Location::Trash.scan(icon_sizes))
                        .await
                    {
                        Ok((_parent_item_opt, items)) => {
                            for path in &*recently_trashed {
                                for item in &items {
                                    if let ItemMetadata::Trash { ref entry, .. } = item.metadata
                                        && &entry.original_path == path
                                    {
                                        paths.push(entry.clone());
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            log::warn!("failed to rescan: {err}");
                        }
                    }

                    Message::UndoTrashStart(paths)
                });
            }
            Message::UndoTrashStart(items) => {
                return self.operation(Operation::Restore { items });
            }
            Message::WindowClose => {
                if let Some(window_id) = self.core.main_window_id() {
                    if self.workspace_clear_pending {
                        self.workspace_window_closing = true;
                        return Task::none();
                    }
                    if self.workspace_window_closing {
                        return Task::none();
                    }
                    if self.owns_workspace
                        && let Some(handler) = self.state_handler.clone()
                        && let Some(snapshot) = self.workspace_snapshot()
                    {
                        self.workspace_window_closing = true;
                        return Task::future(async move {
                            let result = tokio::task::spawn_blocking(move || {
                                handler.set("workspace", Some(snapshot))
                            })
                            .await
                            .map_err(|error| error.to_string())
                            .and_then(|result| result.map_err(|error| error.to_string()));
                            cosmic::action::app(Message::WorkspaceCloseReady(window_id, result))
                        });
                    }
                    return self.close_main_window(window_id);
                }
            }
            Message::WindowCloseRequested(id) => {
                self.remove_window(&id);
            }
            Message::WindowMaximize(id, maximized) => {
                return window::maximize(id, maximized);
            }
            Message::WindowNew => match env::current_exe() {
                Ok(exe) => {
                    // initialize command to spawn another instance of this application
                    let mut command = process::Command::new(&exe);

                    // make the new window open at the same location as the currently active tab by
                    // passing respective command line arguments
                    let entity = self.tab_model.active();
                    let active_tab_location = self.resolved_tab(entity).map(|tab| &tab.location);
                    match active_tab_location {
                        Some(
                            Location::Desktop(path, ..)
                            | Location::Path(path)
                            | Location::Search(SearchLocation::Path(path), ..),
                        ) => {
                            command.arg(path);
                        }
                        Some(Location::Network(uri, ..)) => {
                            command.arg(uri);
                        }
                        Some(Location::Recents | Location::Search(SearchLocation::Recents, ..)) => {
                            command.arg("--recents");
                        }
                        Some(Location::Trash | Location::Search(SearchLocation::Trash, ..)) => {
                            command.arg("--trash");
                        }
                        None => {}
                    };

                    // spawn the new window
                    match command.spawn() {
                        Ok(_child) => {}
                        Err(err) => {
                            log::error!("failed to execute {}: {}", exe.display(), err);
                        }
                    }
                }
                Err(err) => {
                    log::error!("failed to get current executable path: {err}");
                }
            },
            Message::ZoomDefault(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let mut config = self.config.tab;
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    zoom_to_default(tab.config.view, &mut config.icon_sizes);
                }
                return self.update(Message::TabConfig(config));
            }
            Message::ZoomIn(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let mut config = self.config.tab;
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    zoom_in_view(tab.config.view, &mut config.icon_sizes);
                }
                return self.update(Message::TabConfig(config));
            }
            Message::ZoomOut(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let mut config = self.config.tab;
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    zoom_out_view(tab.config.view, &mut config.icon_sizes);
                }
                return self.update(Message::TabConfig(config));
            }
            Message::DndEnterNav(entity) => {
                if let Some(location) = self.nav_model.data::<Location>(entity) {
                    self.nav_dnd_hover = Some((location.clone(), Instant::now()));
                    let location = location.clone();
                    return Task::perform(tokio::time::sleep(HOVER_DURATION), move |()| {
                        cosmic::Action::App(Message::DndHoverLocTimeout(location.clone()))
                    });
                }
            }
            Message::DndExitNav => {
                self.nav_dnd_hover = None;
            }
            Message::DndDropNav(entity, data, action) => {
                self.nav_dnd_hover = None;
                if let Some((location, data)) = self.nav_model.data::<Location>(entity).zip(data) {
                    let kind = match action {
                        DndAction::Move => ClipboardKind::Cut { is_dnd: true },
                        _ => ClipboardKind::Copy,
                    };
                    let ret = match location {
                        Location::Path(p) => self.update(Message::PasteContents(
                            p.clone(),
                            ClipboardPaste {
                                kind,
                                paths: data.paths,
                            },
                        )),
                        Location::Trash if matches!(action, DndAction::Move) => {
                            self.delete(data.paths)
                        }
                        _ => {
                            log::warn!("Copy to trash is not supported.");
                            Task::none()
                        }
                    };
                    return ret;
                }
            }
            Message::DndHoverLocTimeout(location) => {
                if self
                    .nav_dnd_hover
                    .as_ref()
                    .is_some_and(|(loc, i)| *loc == location && i.elapsed() >= HOVER_DURATION)
                {
                    self.nav_dnd_hover = None;
                    let entity = self.tab_model.active();
                    if self.pending_tab_locations.contains_key(&entity) {
                        return Task::none();
                    }
                    let title_opt = match self.tab_model.data_mut::<Tab>(entity) {
                        Some(tab) => {
                            tab.change_location(&location, None);
                            Some(tab.title())
                        }
                        None => None,
                    };
                    if let Some(title) = title_opt {
                        self.tab_model.text_set(entity, title);
                        return Task::batch([
                            self.update_title(),
                            self.update_watcher(),
                            self.update_tab(entity, location, None),
                        ]);
                    }
                }
            }
            Message::DndEnterTab(entity, mimes) => {
                if mimes.iter().all(|m| m.as_str() != "x-cosmic-files/tab-dnd") {
                    self.tab_dnd_hover = Some((entity, Instant::now()));
                    return Task::perform(tokio::time::sleep(HOVER_DURATION), move |()| {
                        cosmic::Action::App(Message::DndHoverTabTimeout(entity))
                    });
                }
            }
            Message::DndExitTab => {
                self.nav_dnd_hover = None;
            }
            Message::DndDropTab(entity, data, action) => {
                self.nav_dnd_hover = None;
                if self
                    .split_panes
                    .and_then(|panes| panes.other(self.tab_model.active()))
                    == Some(entity)
                {
                    return Task::none();
                }
                if let Some((tab, data)) = self.resolved_tab(entity).zip(data) {
                    let kind = match action {
                        DndAction::Move => ClipboardKind::Cut { is_dnd: true },
                        _ => ClipboardKind::Copy,
                    };
                    let ret = match &tab.location {
                        Location::Trash if matches!(action, DndAction::Move) => {
                            self.delete(data.paths)
                        }
                        _ => {
                            if let Some(path) = tab.location.path_opt() {
                                self.update(Message::PasteContents(
                                    path.clone(),
                                    ClipboardPaste {
                                        kind,
                                        paths: data.paths,
                                    },
                                ))
                            } else {
                                log::warn!("{:?} to {:?} is not supported.", action, tab.location);
                                Task::none()
                            }
                        }
                    };
                    return ret;
                }
            }
            Message::DndHoverTabTimeout(entity) => {
                if self
                    .tab_dnd_hover
                    .as_ref()
                    .is_some_and(|(e, i)| *e == entity && i.elapsed() >= HOVER_DURATION)
                {
                    self.tab_dnd_hover = None;
                    if self
                        .split_panes
                        .and_then(|panes| panes.other(self.tab_model.active()))
                        == Some(entity)
                    {
                        return Task::none();
                    }
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::NavBarClose(entity) => {
                if let Some(data) = self.nav_model.data::<MounterData>(entity)
                    && let Some(mounter) = MOUNTERS.get(&data.0)
                {
                    return mounter
                        .unmount(data.1.clone())
                        .map(|()| cosmic::action::none());
                }
            }
            Message::NavBarContext(entity) => {
                self.nav_bar_context_id = entity;

                let tab_entity = self.tab_model.active();
                if let Some(tab) = self.tab_model.data_mut::<Tab>(tab_entity) {
                    // Close location editing if enabled
                    tab.edit_location = None;
                }
            }
            Message::NavMenuAction(action) => match action {
                NavMenuAction::OpenSavedSearch(id) => return self.open_saved_search(id),
                NavMenuAction::EditSavedSearch(id) => {
                    if let Some(search) = self.saved_search(id).cloned() {
                        return self.push_dialog(
                            DialogPage::SavedSearch(SavedSearchEditor {
                                label: search.label.clone(),
                                root: search.root.path().to_path_buf(),
                                root_input: None,
                                query: search.query.clone(),
                                show_hidden: search.show_hidden,
                                preferences: search.preferences,
                                existing: Some(search),
                            }),
                            Some(self.dialog_text_input.clone()),
                        );
                    }
                }
                NavMenuAction::RemoveSavedSearch(id) => {
                    return Self::save_search_changes(move || {
                        let store = SavedSearchStore::new()?;
                        store.remove(id)?;
                        Ok(store.load()?)
                    });
                }
                NavMenuAction::ClearRecents => match recently_used_xbel::clear_recently_used() {
                    Ok(()) => {}
                    Err(err) => {
                        log::warn!("failed to clear recents history: {}", err);
                    }
                },
                NavMenuAction::EmptyTrash => {
                    return self
                        .push_dialog(DialogPage::EmptyTrash, Some(EMPTY_TRASH_BUTTON_ID.clone()));
                }
                NavMenuAction::Open(entity) => {
                    if let Some(
                        favorite @ Favorite::PinnedFile {
                            identity: Some(_), ..
                        },
                    ) = self.nav_model.data::<Favorite>(entity)
                    {
                        return Self::open_file_pin(favorite.clone());
                    }
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                        .cloned()
                    {
                        return self.open_file(&[path]);
                    }
                }
                NavMenuAction::OpenWith(entity) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                        .cloned()
                    {
                        match item_from_path(&path, IconSizes::default()) {
                            Ok(item) => {
                                return self.push_dialog(
                                    DialogPage::OpenWith {
                                        path,
                                        mime: item.mime,
                                        selected: 0,
                                        store_opt: "x-scheme-handler/mime"
                                            .parse::<mime_guess::Mime>()
                                            .ok()
                                            .and_then(|mime| {
                                                self.mime_app_cache.get(&mime).first().cloned()
                                            }),
                                        search_app_name: String::new(),
                                    },
                                    None,
                                );
                            }
                            Err(err) => {
                                log::warn!(
                                    "failed to get item for path {}: {}",
                                    path.display(),
                                    err
                                );
                            }
                        }
                    }
                }
                NavMenuAction::RunContextAction(entity, action) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                        .cloned()
                    {
                        let paths = vec![path];
                        if let Some(preset) = self.config.context_actions.get(action) {
                            if preset.confirm {
                                return self.push_dialog(
                                    DialogPage::RunContextAction {
                                        action,
                                        paths: paths.into_boxed_slice(),
                                    },
                                    Some(CONFIRM_CONTEXT_ACTION_BUTTON_ID.clone()),
                                );
                            }
                            context_action::run(&self.config.context_actions, action, &paths);
                        } else {
                            log::warn!("invalid context action index `{action}`");
                        }
                    }
                }
                NavMenuAction::OpenInNewTab(entity) => {
                    let open_task = match self.nav_model.data::<Location>(entity) {
                        Some(Location::Network(uri, display_name, path)) => self.open_tab(
                            Location::Network(uri.clone(), display_name.clone(), path.clone()),
                            false,
                            None,
                        ),
                        Some(Location::Path(path)) => {
                            self.open_tab(Location::Path(path.clone()), false, None)
                        }
                        Some(Location::Recents) => self.open_tab(Location::Recents, false, None),
                        Some(Location::Trash) => self.open_tab(Location::Trash, false, None),
                        _ => Task::none(),
                    };

                    return open_task;
                }

                // Open the selected path in a new cosmic-files window.
                NavMenuAction::OpenInNewWindow(entity) => 'open_in_new_window: {
                    if let Some(location) = self.nav_model.data::<Location>(entity) {
                        match env::current_exe() {
                            Ok(exe) => {
                                let mut command = process::Command::new(&exe);
                                match location {
                                    Location::Path(path) => {
                                        command.arg(path);
                                    }
                                    Location::Trash => {
                                        command.arg("--trash");
                                    }
                                    Location::Network(uri, _, Some(_)) => {
                                        command.arg(uri);
                                    }
                                    Location::Network(..) => {
                                        command.arg("--network");
                                    }
                                    Location::Recents => {
                                        command.arg("--recents");
                                    }
                                    _ => {
                                        log::error!(
                                            "unsupported location for open in new window: {location:?}"
                                        );
                                        break 'open_in_new_window;
                                    }
                                }
                                match command.spawn() {
                                    Ok(_child) => {}
                                    Err(err) => {
                                        log::error!("failed to execute {}: {}", exe.display(), err);
                                    }
                                }
                            }
                            Err(err) => {
                                log::error!("failed to get current executable path: {err}");
                            }
                        }
                    }
                }

                NavMenuAction::Preview(entity) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                    {
                        match item_from_path(path, IconSizes::default()) {
                            Ok(item) => {
                                self.context_page = ContextPage::Preview(
                                    None,
                                    PreviewKind::Custom(PreviewItem(Box::new(item))),
                                );
                                self.set_show_context(true);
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

                NavMenuAction::RemoveFromSidebar(entity) => {
                    if let Some(favorite) = self.nav_model.data::<Favorite>(entity).cloned() {
                        return self.edit_favorites(|favorites| {
                            favorites.retain(|entry| entry != &favorite)
                        });
                    }
                }

                NavMenuAction::ChangeSidebarLabel(entity) => {
                    if let Some(favorite) = self.nav_model.data::<Favorite>(entity).cloned() {
                        let label = favorite.display_name().unwrap_or_else(|| fl!("filesystem"));
                        return Task::batch([
                            self.dialog_pages
                                .push_back(DialogPage::ChangeSidebarLabel { favorite, label }),
                            widget::text_input::focus(self.dialog_text_input.clone()),
                            widget::text_input::select_all(self.dialog_text_input.clone()),
                        ]);
                    }
                }
                NavMenuAction::ReselectFilePin(entity) => {
                    if let Some(favorite @ Favorite::PinnedFile { .. }) =
                        self.nav_model.data::<Favorite>(entity).cloned()
                    {
                        return self.select_file_for_pin(favorite);
                    }
                }
            },
            Message::Recents => {
                if self.config.show_recents {
                    return self.open_tab(Location::Recents, false, None);
                }
            }
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            Message::OutputEvent(output_event, output) => {
                match output_event {
                    OutputEvent::Created(output_info_opt) => {
                        let output_id = output.id();
                        log::info!("output {output_id}: created");

                        let surface_id = WindowId::unique();
                        if let Some(old_surface_id) =
                            self.surface_ids.insert(output.clone(), surface_id)
                        {
                            //TODO: remove old surface?
                            log::warn!(
                                "output {output_id}: already had surface ID {old_surface_id:?}"
                            );
                        }

                        let display = match output_info_opt {
                            Some(output_info) => match output_info.name {
                                Some(output_name) => {
                                    self.surface_names.insert(surface_id, output_name.clone());
                                    output_name
                                }
                                None => {
                                    log::warn!("output {output_id}: no output name");
                                    String::new()
                                }
                            },
                            None => {
                                log::warn!("output {output_id}: no output info");
                                String::new()
                            }
                        };

                        let (entity, command) = self.open_tab_entity(
                            Location::Desktop(crate::desktop_dir(), display, self.config.desktop),
                            false,
                            None,
                            widget::Id::unique(),
                            Some(surface_id),
                            None,
                            false,
                        );
                        self.windows
                            .insert(surface_id, Window::new(WindowKind::Desktop(entity)));
                        return Task::batch([
                            command,
                            cosmic::task::message(cosmic::Action::Surface(
                                cosmic::surface::action::app_layer_shell(
                                    |_| Default::default(),
                                    move |_: &mut App| SctkLayerSurfaceSettings {
                                        id: surface_id,
                                        layer: Layer::Bottom,
                                        keyboard_interactivity: KeyboardInteractivity::OnDemand,
                                        input_zone: None,
                                        anchor: Anchor::TOP
                                            | Anchor::BOTTOM
                                            | Anchor::LEFT
                                            | Anchor::RIGHT,
                                        output: IcedOutput::Output(output.clone()),
                                        namespace: "cosmic-files-applet".into(),
                                        size: Some((None, None)),
                                        margin: IcedMargin {
                                            top: 0,
                                            bottom: 0,
                                            left: 0,
                                            right: 0,
                                        },
                                        exclusive_zone: 0,
                                        size_limits: Limits::NONE.min_width(1.0).min_height(1.0),
                                    },
                                    None,
                                ),
                            )),
                            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                            overlap_notify(surface_id, true),
                        ]);
                    }
                    OutputEvent::Removed => {
                        log::info!("output {}: removed", output.id());
                        match self.surface_ids.remove(&output) {
                            Some(surface_id) => {
                                self.remove_window(&surface_id);
                                self.surface_names.remove(&surface_id);
                                return destroy_layer_surface(surface_id);
                            }
                            None => {
                                log::warn!("output {}: no surface found", output.id());
                            }
                        }
                    }
                    OutputEvent::InfoUpdate(_output_info) => {
                        log::info!("output {}: info update", output.id());
                    }
                }
            }
            Message::Cosmic(cosmic) => {
                // Forward cosmic messages
                return Task::perform(async move { cosmic }, cosmic::action::cosmic);
            }
            Message::None => {}
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            Message::Overlap(w_id, overlap_notify_event) => match overlap_notify_event {
                OverlapNotifyEvent::OverlapLayerAdd {
                    identifier,
                    namespace,
                    logical_rect,
                    exclusive,
                    ..
                } => {
                    if exclusive > 0 || namespace == "Dock" || namespace == "Panel" {
                        self.overlap.insert(identifier, (w_id, logical_rect));
                        self.handle_overlap();
                    }
                }
                OverlapNotifyEvent::OverlapLayerRemove { identifier } => {
                    self.overlap.remove(&identifier);
                    self.handle_overlap();
                }
                _ => {}
            },
            Message::Size(window_id, size) => {
                if self.core.main_window_id() == Some(window_id) {
                    let was_compact = self.uses_compact_details();
                    self.size = Some(size);
                    if was_compact != self.uses_compact_details() {
                        return if was_compact && self.dialog_pages.front().is_none() {
                            self.focus_active_file()
                        } else {
                            self.focus_compact_details()
                        };
                    }
                } else {
                    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                    self.layer_sizes.insert(window_id, size);
                }
            }
            Message::Eject => {
                #[cfg(feature = "gvfs")]
                {
                    let mut paths = self.selected_paths(None);
                    if let Some(p) = paths.next() {
                        {
                            for (k, mounter_items) in &self.mounter_items {
                                if let Some(mounter) = MOUNTERS.get(k)
                                    && let Some(item) = mounter_items
                                        .iter()
                                        .find(|&item| item.path().is_some_and(|path| path == p))
                                {
                                    return mounter
                                        .unmount(item.clone())
                                        .map(|()| cosmic::action::none());
                                }
                            }
                        }
                    }
                }
            }
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            Message::Focused(id) => {
                if let Some(w) = self.windows.get(&id) {
                    match &w.kind {
                        WindowKind::Desktop(entity) => self.tab_model.activate(*entity),
                        _ => {}
                    };
                }
                // Check clipboard when window gains focus
                // HACK: Wait a moment for the data to be available.
                return cosmic::task::future(async {
                    _ = tokio::time::sleep(Duration::from_millis(300)).await;
                    cosmic::action::app(Message::CheckClipboard)
                });
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
            Message::SaveSortNames => {
                self.must_save_sort_names = false;
                if let Some(state_handler) = self.state_handler.as_ref()
                    && let Err(err) = state_handler
                        .set::<&FxOrderMap<String, (HeadingOptions, bool)>>(
                            "sort_names",
                            &self.state.sort_names,
                        )
                {
                    log::warn!("Failed to save sort names: {err:?}");
                }
            }
            Message::NetworkDriveOpenEntityAfterMount { entity } => {
                return self.on_nav_select(entity);
            }
            Message::NetworkDriveOpenTabAfterMount { location } => {
                return self.open_tab(location, false, None);
            }
            Message::ReorderTab(ReorderEvent {
                dragged,
                target,
                position,
            }) => {
                _ = self.tab_model.reorder(dragged, target, position);
            }
        }

        Task::none()
    }

    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Message>> {
        if !self.core.window.show_context || self.uses_compact_details() {
            return None;
        }

        Some(match &self.context_page {
            ContextPage::About => context_drawer::about(
                &self.about,
                |url| Message::LaunchUrl(url.to_string()),
                Message::ToggleContextPage(ContextPage::About),
            ),
            ContextPage::EditHistory => context_drawer::context_drawer(
                self.edit_history(),
                Message::ToggleContextPage(ContextPage::EditHistory),
            )
            .title(fl!("edit-history")),
            ContextPage::NetworkDrive => {
                let mut text_input =
                    widget::text_input(fl!("enter-server-address"), &self.network_drive_input);
                let button = if self.network_drive_connecting.is_some() {
                    widget::button::standard(fl!("connecting"))
                } else {
                    text_input = text_input
                        .on_input(Message::NetworkDriveInput)
                        .on_submit(|_| Message::NetworkDriveSubmit);
                    widget::button::standard(fl!("connect")).on_press(Message::NetworkDriveSubmit)
                };
                context_drawer::context_drawer(
                    self.network_drive(),
                    Message::ToggleContextPage(ContextPage::NetworkDrive),
                )
                .title(fl!("add-network-drive"))
                .header(text_input)
                .footer(widget::row::with_children([
                    widget::space::horizontal().into(),
                    button.into(),
                ]))
            }
            ContextPage::Preview(entity_opt, kind) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let actions = self
                    .tab_model
                    .data::<Tab>(entity)
                    .and_then(|tab| {
                        let mut selected =
                            tab.items_opt()?.iter().filter(|item| item.state.selected);

                        match (selected.next(), selected.next()) {
                            // Exactly one item
                            (Some(item), None) => Some(
                                item.preview_actions()
                                    .map(move |x| Message::TabMessage(Some(entity), x)),
                            ),
                            // Zero or more than one item
                            _ => None,
                        }
                    })
                    .unwrap_or_else(|| widget::space::horizontal().into());
                context_drawer::context_drawer(
                    self.preview(entity_opt, kind, true)
                        .map(move |x| Message::TabMessage(Some(entity), x)),
                    Message::ToggleContextPage(ContextPage::Preview(Some(entity), kind.clone())),
                )
                .actions(actions)
            }
            ContextPage::Settings => context_drawer::context_drawer(
                self.settings(),
                Message::ToggleContextPage(ContextPage::Settings),
            )
            .title(fl!("settings")),
        })
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        let Some(dialog_page) = self.dialog_pages.front() else {
            let entity = self.tab_model.active();
            if let Some(tab) = self.tab_model.data::<Tab>(entity)
                && tab.gallery
            {
                return Some(
                    tab.gallery_view()
                        .map(move |message| Message::TabMessage(Some(entity), message)),
                );
            }
            if self.uses_compact_details()
                && let ContextPage::Preview(entity_opt, kind) = &self.context_page
            {
                let entity = entity_opt.unwrap_or(entity);
                let content = self
                    .preview(entity_opt, kind, true)
                    .map(move |message| Message::TabMessage(Some(entity), message));
                let mut details = widget::dialog()
                    .title(fl!("details"))
                    .width(Length::Fill)
                    .max_width(680.0);
                if matches!(kind, PreviewKind::Selected)
                    && let Some(tab) = self.resolved_tab(entity)
                {
                    let mut selected = tab.selected_items();
                    if let (Some(item), None) = (selected.next(), selected.next()) {
                        details =
                            details
                                .control(item.preview_actions().map(move |message| {
                                    Message::TabMessage(Some(entity), message)
                                }));
                    }
                }
                return Some(
                    details
                        .control(widget::scrollable(content).height(Length::Fill))
                        .primary_action(
                            widget::button::standard(fl!("close-details"))
                                .id(self.compact_details_close_id.clone())
                                .on_press(Message::CloseCompactDetails),
                        )
                        .into(),
                );
            }
            return None;
        };

        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();

        let dialog = match dialog_page {
            DialogPage::Compress {
                paths,
                to,
                name,
                archive_type,
                password,
            } => {
                let mut dialog = widget::dialog().title(fl!("create-archive"));

                let complete_maybe = if name.is_empty() {
                    None
                } else if name == "." || name == ".." {
                    dialog = dialog.tertiary_action(widget::text::body(fl!(
                        "name-invalid",
                        filename = name.as_str()
                    )));
                    None
                } else if name.contains('/') {
                    dialog = dialog.tertiary_action(widget::text::body(fl!("name-no-slashes")));
                    None
                } else {
                    let extension = archive_type.extension();
                    let name = format!("{name}{extension}");
                    let path = to.join(&name);
                    if path.exists() {
                        dialog =
                            dialog.tertiary_action(widget::text::body(fl!("file-already-exists")));
                        None
                    } else {
                        if name.starts_with('.') {
                            dialog = dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                        }
                        Some(Message::DialogComplete)
                    }
                };

                let archive_types = ArchiveType::all();
                let selected = archive_types.iter().position(|&x| x == *archive_type);
                dialog = dialog
                    .primary_action(
                        widget::button::suggested(fl!("create"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(fl!("file-name")).into(),
                            widget::row::with_children([
                                widget::text_input("", name.as_str())
                                    .id(self.dialog_text_input.clone())
                                    .on_input(move |name| {
                                        Message::DialogUpdate(DialogPage::Compress {
                                            paths: paths.clone(),
                                            to: to.clone(),
                                            name,
                                            archive_type: *archive_type,
                                            password: password.clone(),
                                        })
                                    })
                                    .on_submit_maybe(
                                        complete_maybe.clone().map(|maybe| move |_| maybe.clone()),
                                    )
                                    .into(),
                                Element::from(widget::dropdown(
                                    archive_types,
                                    selected,
                                    move |index| index,
                                ))
                                .map(|index| {
                                    Message::DialogUpdate(DialogPage::Compress {
                                        paths: paths.clone(),
                                        to: to.clone(),
                                        name: name.clone(),
                                        archive_type: archive_types[index],
                                        password: password.clone(),
                                    })
                                }),
                            ])
                            .align_y(Alignment::Center)
                            .spacing(space_xxs)
                            .into(),
                        ])
                        .spacing(space_xxs),
                    );

                if *archive_type == ArchiveType::Zip {
                    let password_unwrapped = password.clone().unwrap_or_default();
                    dialog = dialog.control(widget::column::with_children([
                        widget::text::body(fl!("password")).into(),
                        widget::text_input("", password_unwrapped)
                            .password()
                            .on_input(move |password_unwrapped| {
                                Message::DialogUpdate(DialogPage::Compress {
                                    paths: paths.clone(),
                                    to: to.clone(),
                                    name: name.clone(),
                                    archive_type: *archive_type,
                                    password: Some(password_unwrapped),
                                })
                            })
                            .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                            .into(),
                    ]));
                }

                dialog
            }
            DialogPage::EmptyTrash => widget::dialog()
                .title(fl!("empty-trash-title"))
                .body(fl!("empty-trash-warning"))
                .primary_action(
                    widget::button::suggested(fl!("empty-trash"))
                        .on_press(Message::DialogComplete)
                        .id(EMPTY_TRASH_BUTTON_ID.clone()),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::FailedOperation(id) => {
                //TODO: try next dialog page (making sure index is used by Dialog messages)?
                let (operation, _, err) = self.failed_operations.get(id)?;

                //TODO: nice description of error
                widget::dialog()
                    .title(fl!("failed-operation-title"))
                    .body(format!("{}\n{err}", operation.failure_summary()))
                    .icon(icon::from_name("dialog-error").size(64))
                    //TODO: retry action
                    .primary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::FailedOperations(ids) => {
                let errors: Vec<String> = ids
                    .iter()
                    .filter_map(|id| match self.failed_operations.get(id) {
                        Some((operation, _, err)) => {
                            Some(format!("{}\n{err}", operation.failure_summary()))
                        }
                        _ => None,
                    })
                    .collect();

                //TODO: nice description of error
                widget::dialog()
                    .title(fl!("failed-operations-title"))
                    .body(errors.join("\n\n"))
                    .icon(icon::from_name("dialog-error").size(64))
                    //TODO: retry action
                    .primary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::ExtractPassword { id, password } => widget::dialog()
                .title(fl!("extract-password-required"))
                .icon(icon::from_name("dialog-error").size(64))
                .control(
                    widget::text_input("", password)
                        .password()
                        .on_input(move |password| {
                            Message::DialogUpdate(DialogPage::ExtractPassword { id: *id, password })
                        })
                        .on_submit(|_| Message::DialogComplete)
                        .id(self.dialog_text_input.clone()),
                )
                .primary_action(
                    widget::button::suggested(fl!("extract-here"))
                        .on_press(Message::DialogComplete),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::MountError {
                mounter_key: _,
                item: _,
                error,
            } => widget::dialog()
                .title(fl!("mount-error"))
                .body(error)
                .icon(icon::from_name("dialog-error").size(64))
                .primary_action(
                    widget::button::standard(fl!("try-again"))
                        .on_press(Message::DialogComplete)
                        .id(MOUNT_ERROR_TRY_AGAIN_BUTTON_ID.clone()),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::NetworkAuth {
                mounter_key,
                uri,
                auth,
                auth_tx,
            } => {
                //TODO: use URI!
                let mut controls = widget::column::with_capacity(4);
                let mut id_assigned = false;

                if let Some(username) = &auth.username_opt {
                    //TODO: what should submit do?
                    let mut input = widget::text_input(fl!("username"), username)
                        .on_input(move |value| {
                            Message::DialogUpdate(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    username_opt: Some(value),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            })
                        })
                        .on_submit(|_| Message::DialogComplete);
                    if !id_assigned {
                        input = input.id(self.dialog_text_input.clone());
                        id_assigned = true;
                    }
                    controls = controls.push(input);
                }

                if let Some(domain) = &auth.domain_opt {
                    //TODO: what should submit do?
                    let mut input = widget::text_input(fl!("domain"), domain)
                        .on_input(move |value| {
                            Message::DialogUpdate(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    domain_opt: Some(value),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            })
                        })
                        .on_submit(|_| Message::DialogComplete);
                    if !id_assigned {
                        input = input.id(self.dialog_text_input.clone());
                        id_assigned = true;
                    }
                    controls = controls.push(input);
                }

                if let Some(password) = &auth.password_opt {
                    //TODO: what should submit do?
                    //TODO: button for showing password
                    let mut input = widget::secure_input(fl!("password"), password, None, true)
                        .on_input(move |value| {
                            Message::DialogUpdate(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    password_opt: Some(value),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            })
                        })
                        .on_submit(|_| Message::DialogComplete);
                    if !id_assigned {
                        input = input.id(self.dialog_text_input.clone());
                    }
                    controls = controls.push(input);
                }

                if let Some(remember) = &auth.remember_opt {
                    //TODO: what should submit do?
                    //TODO: button for showing password
                    controls = controls.push(
                        widget::checkbox(*remember)
                            .label(fl!("remember-password"))
                            .on_toggle(move |value| {
                                Message::DialogUpdate(DialogPage::NetworkAuth {
                                    mounter_key: *mounter_key,
                                    uri: uri.clone(),
                                    auth: MounterAuth {
                                        remember_opt: Some(value),
                                        ..auth.clone()
                                    },
                                    auth_tx: auth_tx.clone(),
                                })
                            }),
                    );
                }

                let mut parts = auth.message.splitn(2, '\n');
                let title = parts.next().unwrap_or_default();
                let body = parts.next().unwrap_or_default();

                let mut widget = widget::dialog()
                    .title(title)
                    .body(body)
                    .control(controls.spacing(space_s))
                    .primary_action(
                        widget::button::suggested(fl!("connect")).on_press(Message::DialogComplete),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    );

                if let Some(_anonymous) = &auth.anonymous_opt {
                    widget = widget.tertiary_action(
                        widget::button::text(fl!("connect-anonymously")).on_press(
                            Message::DialogUpdateComplete(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    anonymous_opt: Some(true),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            }),
                        ),
                    );
                }

                widget
            }
            DialogPage::NetworkError {
                mounter_key: _,
                uri: _,
                error,
            } => widget::dialog()
                .title(fl!("network-drive-error"))
                .body(error)
                .icon(icon::from_name("dialog-error").size(64))
                .primary_action(
                    widget::button::standard(fl!("try-again")).on_press(Message::DialogComplete),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::NewItem { parent, name, dir } => {
                let mut dialog = widget::dialog().title(if *dir {
                    fl!("create-new-folder")
                } else {
                    fl!("create-new-file")
                });

                let complete_maybe = if name.is_empty() {
                    None
                } else if name == "." || name == ".." {
                    dialog = dialog.tertiary_action(widget::text::body(fl!(
                        "name-invalid",
                        filename = name.as_str()
                    )));
                    None
                } else if name.contains('/') {
                    dialog = dialog.tertiary_action(widget::text::body(fl!("name-no-slashes")));
                    None
                } else {
                    let path = parent.join(name);
                    if path.exists() {
                        if path.is_dir() {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("folder-already-exists")));
                        } else {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("file-already-exists")));
                        }
                        None
                    } else {
                        if name.starts_with('.') {
                            dialog = dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                        }
                        Some(Message::DialogComplete)
                    }
                };

                dialog
                    .primary_action(
                        widget::button::suggested(fl!("save"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(if *dir {
                                fl!("folder-name")
                            } else {
                                fl!("file-name")
                            })
                            .into(),
                            widget::text_input("", name.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(move |name| {
                                    Message::DialogUpdate(DialogPage::NewItem {
                                        parent: parent.clone(),
                                        name,
                                        dir: *dir,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::RunContextAction { action, paths } => {
                let name = self
                    .config
                    .context_actions
                    .get(*action)
                    .map_or_else(|| fl!("context-action"), |preset| preset.name.clone());

                widget::dialog()
                    .title(fl!("context-action-confirm-title", name = name))
                    .body(fl!("context-action-confirm-warning", items = paths.len()))
                    .icon(icon::from_name("dialog-error").size(64))
                    .primary_action(
                        widget::button::suggested(fl!("run"))
                            .on_press(Message::DialogComplete)
                            .id(CONFIRM_CONTEXT_ACTION_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::OpenWith {
                path,
                mime,
                selected,
                store_opt,
                search_app_name,
                ..
            } => {
                let name = match path.file_name() {
                    Some(file_name) => file_name.to_str(),
                    None => path.as_os_str().to_str(),
                };

                let mut column = widget::list_column();
                let mut available_apps = self.mime_app_cache.get_apps_for_mime(mime, true);
                available_apps.retain(|(app, _)| {
                    app.name
                        .to_lowercase()
                        .trim()
                        .contains(search_app_name.to_lowercase().as_str().trim())
                });
                let item_height = 32.0;
                let mut displayed_default = false;
                let mut last_kind = MimeAppMatch::Exact;
                for (i, &(app, kind)) in available_apps.iter().enumerate() {
                    if kind != last_kind {
                        match kind {
                            MimeAppMatch::Related => {
                                column = column.add(widget::text::heading(fl!("related-apps")));
                            }
                            MimeAppMatch::Other => {
                                column = column.add(widget::text::heading(fl!("other-apps")));
                            }
                            _ => {}
                        }
                        last_kind = kind;
                    }
                    column = column.add(
                        widget::mouse_area(
                            widget::button::custom(
                                widget::row::with_children([
                                    icon(app.icon()).size(32).into(),
                                    if app.is_default(mime) && !displayed_default {
                                        displayed_default = true;
                                        widget::text::body(fl!(
                                            "default-app",
                                            name = Some(app.name.as_str())
                                        ))
                                        .into()
                                    } else {
                                        widget::text::body(app.name.clone()).into()
                                    },
                                    widget::space::horizontal().into(),
                                    if *selected == i {
                                        icon::from_name("checkbox-checked-symbolic").size(16).into()
                                    } else {
                                        widget::space::horizontal()
                                            .width(Length::Fixed(16.0))
                                            .into()
                                    },
                                ])
                                .spacing(space_s)
                                .height(Length::Fixed(item_height))
                                .align_y(Alignment::Center),
                            )
                            .width(Length::Fill)
                            .class(theme::Button::MenuItem)
                            .force_enabled(true),
                        )
                        .on_press(Message::OpenWithSelection(i))
                        .on_double_press(Message::DialogComplete),
                    );
                }

                let mut dialog = widget::dialog()
                    .title(fl!("open-with-title", name = name))
                    .primary_action(
                        widget::button::suggested(fl!("open"))
                            .on_press(Message::DialogComplete)
                            .id(CONFIRM_OPEN_WITH_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::text_input::search_input(
                            fl!("search-application"),
                            search_app_name,
                        )
                        .id(self.dialog_text_input.clone())
                        .on_clear(Message::OpenWithSearchClear)
                        .on_input(move |search_app_name| {
                            Message::DialogUpdate(DialogPage::OpenWith {
                                path: path.clone(),
                                mime: mime.clone(),
                                selected: *selected,
                                store_opt: store_opt.clone(),
                                search_app_name,
                            })
                        })
                        .on_submit(|_| Message::DialogComplete),
                    )
                    .control(widget::scrollable(column).height({
                        let max_size = self
                            .size
                            .map_or(480.0, |size| (size.height - 256.0).min(480.0));
                        // (32 (item_height) + 5.0 (custom button padding)) + (space_xxs (list item spacing) * 2)
                        let scrollable_height = available_apps.len() as f32
                            * f32::from(space_xxs).mul_add(2.0, item_height + 5.0);

                        if scrollable_height > max_size {
                            Length::Fixed(max_size)
                        } else {
                            Length::Shrink
                        }
                    }));

                if let Some(app) = store_opt {
                    dialog = dialog.tertiary_action(
                        widget::button::text(fl!("browse-store", store = app.name.as_str()))
                            .on_press(Message::OpenWithBrowse),
                    );
                }

                dialog
            }
            DialogPage::TransferError(error) => widget::dialog()
                .title(fl!("error"))
                .body(error.clone())
                .primary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::PaneTransfer {
                paths,
                source,
                destination,
                move_files,
                ..
            } => {
                let action = if *move_files {
                    fl!("move-to-button-label")
                } else {
                    fl!("copy-to-button-label")
                };
                widget::dialog()
                    .title(if *move_files {
                        fl!("pane-move-confirm-title")
                    } else {
                        fl!("pane-copy-confirm-title")
                    })
                    .body(fl!(
                        "pane-transfer-details",
                        selection = fl!("selected-items", items = paths.len()),
                        source = source.as_str(),
                        destination = destination.display().to_string()
                    ))
                    .primary_action(
                        widget::button::suggested(action)
                            .on_press(Message::DialogComplete)
                            .id(PANE_TRANSFER_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::PermanentlyDelete { paths, .. } => {
                let target = if paths.len() == 1 {
                    format!(
                        "\"{}\"",
                        paths[0].file_name().map_or_else(
                            || paths[0].to_string_lossy(),
                            std::ffi::OsStr::to_string_lossy
                        )
                    )
                } else {
                    fl!("selected-items", items = paths.len())
                };

                widget::dialog()
                    .title(fl!("permanently-delete-question"))
                    .primary_action(
                        widget::button::destructive(fl!("delete"))
                            .on_press(Message::DialogComplete)
                            .id(PERMANENT_DELETE_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(widget::text(fl!(
                        "permanently-delete-warning",
                        target = target
                    )))
            }
            DialogPage::DeleteTrash { items } => {
                let target = if items.len() == 1 {
                    format!("\"{}\"", items[0].name.to_string_lossy())
                } else {
                    fl!("selected-items", items = items.len())
                };

                widget::dialog()
                    .title(fl!("permanently-delete-question"))
                    .primary_action(
                        widget::button::destructive(fl!("delete"))
                            .on_press(Message::DialogComplete)
                            .id(DELETE_TRASH_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(widget::text(fl!(
                        "permanently-delete-warning",
                        target = target
                    )))
            }
            DialogPage::ChangeSidebarLabel { favorite, label } => {
                let favorite = favorite.clone();
                let complete_maybe = if label.trim().is_empty() {
                    None
                } else {
                    Some(Message::DialogComplete)
                };

                widget::dialog()
                    .title(fl!("change-sidebar-label"))
                    .primary_action(
                        widget::button::suggested(fl!("save"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(fl!("sidebar-label")).into(),
                            widget::text_input("", label.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(move |label| {
                                    Message::DialogUpdate(DialogPage::ChangeSidebarLabel {
                                        favorite: favorite.clone(),
                                        label,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::SavedSearch(editor) => {
                let complete = editor.valid().then_some(Message::DialogComplete);
                let title = if editor.existing.is_some() {
                    fl!("edit-saved-search")
                } else {
                    fl!("save-search")
                };
                let root = editor
                    .root_input
                    .clone()
                    .unwrap_or_else(|| editor.root.display().to_string());
                widget::dialog()
                    .title(title)
                    .primary_action(
                        widget::button::suggested(fl!("save")).on_press_maybe(complete.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(fl!("name")).into(),
                            widget::text_input("", editor.label.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(|label| {
                                    let mut editor = editor.clone();
                                    editor.label = label;
                                    Message::DialogUpdate(DialogPage::SavedSearch(editor))
                                })
                                .on_submit_maybe(complete.map(|message| move |_| message.clone()))
                                .into(),
                            widget::text::body(fl!("search-input")).into(),
                            widget::text_input("", editor.query.as_str())
                                .on_input(|query| {
                                    let mut editor = editor.clone();
                                    editor.query = query;
                                    Message::DialogUpdate(DialogPage::SavedSearch(editor))
                                })
                                .into(),
                            widget::text::body(fl!("saved-search-folder")).into(),
                            widget::text_input("", root)
                                .on_input(|root| {
                                    let mut editor = editor.clone();
                                    editor.root_input = Some(root);
                                    Message::DialogUpdate(DialogPage::SavedSearch(editor))
                                })
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::RenameItem {
                from,
                parent,
                name,
                dir,
            } => {
                //TODO: combine logic with NewItem
                let mut dialog = widget::dialog().title(if *dir {
                    fl!("rename-folder")
                } else {
                    fl!("rename-file")
                });

                let complete_maybe = if name.is_empty() {
                    None
                } else if name == "." || name == ".." {
                    dialog = dialog.tertiary_action(widget::text::body(fl!(
                        "name-invalid",
                        filename = name.as_str()
                    )));
                    None
                } else if name.contains('/') {
                    dialog = dialog.tertiary_action(widget::text::body(fl!("name-no-slashes")));
                    None
                } else {
                    let path = parent.join(name);
                    if *from != path && path.exists() {
                        if path.is_dir() {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("folder-already-exists")));
                        } else {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("file-already-exists")));
                        }
                        None
                    } else {
                        if name.starts_with('.') {
                            dialog = dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                        }
                        Some(Message::DialogComplete)
                    }
                };

                dialog
                    .primary_action(
                        widget::button::suggested(fl!("rename-confirm"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(if *dir {
                                fl!("folder-name")
                            } else {
                                fl!("file-name")
                            })
                            .into(),
                            widget::text_input("", name.as_str())
                                .id(self.dialog_text_input.clone())
                                .double_click_select_delimiter('.')
                                .on_input(move |name| {
                                    Message::DialogUpdate(DialogPage::RenameItem {
                                        from: from.clone(),
                                        parent: parent.clone(),
                                        name,
                                        dir: *dir,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::Replace {
                request_id,
                from,
                to,
                can_apply_to_remaining,
                apply_to_all,
                can_replace,
                ..
            } => {
                let military_time = self.config.tab.military_time;
                let respond = |result| Message::ReplaceResult(request_id.clone(), result);
                let dialog = widget::dialog()
                    .title(fl!("replace-title", filename = to.name.as_str()))
                    .body(if *can_replace {
                        fl!("replace-warning-operation")
                    } else {
                        fl!("replace-warning-same-operation")
                    })
                    .control(
                        to.replace_view(fl!("original-file"), military_time)
                            .map(|x| Message::TabMessage(None, x)),
                    )
                    .control(
                        from.replace_view(fl!("replace-with"), military_time)
                            .map(|x| Message::TabMessage(None, x)),
                    )
                    .primary_action(widget::button::destructive(fl!("replace")).on_press_maybe(
                        can_replace.then(|| respond(ReplaceResult::Replace(*apply_to_all))),
                    ))
                    .secondary_action(
                        widget::button::standard(fl!("skip"))
                            .on_press(respond(ReplaceResult::Skip(*apply_to_all))),
                    )
                    .tertiary_action(
                        widget::row::with_children([
                            widget::button::text(fl!("cancel"))
                                .id(request_id.clone())
                                .on_press(respond(ReplaceResult::Cancel))
                                .into(),
                            widget::button::text(fl!("keep-both"))
                                .on_press(respond(ReplaceResult::KeepBoth))
                                .into(),
                        ])
                        .spacing(theme::spacing().space_xxs),
                    );
                if *can_apply_to_remaining {
                    dialog.control(
                        widget::checkbox(*apply_to_all)
                            .label(fl!("apply-conflict-choice-to-remaining"))
                            .on_toggle(|apply| Message::ReplaceScope(request_id.clone(), apply)),
                    )
                } else {
                    dialog
                }
            }
            DialogPage::SetExecutableAndLaunch { path } => {
                let name = match path.file_name() {
                    Some(file_name) => file_name.to_str(),
                    None => path.as_os_str().to_str(),
                };
                widget::dialog()
                    .title(fl!("set-executable-and-launch"))
                    .primary_action(
                        widget::button::text(fl!("set-and-launch"))
                            .class(theme::Button::Suggested)
                            .on_press(Message::DialogComplete)
                            .id(SET_EXECUTABLE_AND_LAUNCH_CONFIRM_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::text(fl!("cancel"))
                            .class(theme::Button::Standard)
                            .on_press(Message::DialogCancel),
                    )
                    .control(widget::text::text(fl!(
                        "set-executable-and-launch-description",
                        name = name
                    )))
            }
            DialogPage::FavoritePathError { path, .. } => widget::dialog()
                .title(fl!("favorite-path-error"))
                .body(fl!(
                    "favorite-path-error-description",
                    path = path.as_os_str().to_str()
                ))
                .icon(icon::from_name("dialog-error").size(64))
                .primary_action(
                    widget::button::destructive(fl!("remove"))
                        .on_press(Message::DialogComplete)
                        .id(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                )
                .secondary_action(
                    widget::button::standard(fl!("keep")).on_press(Message::DialogCancel),
                ),
            DialogPage::FilePinUnavailable(favorite) => widget::dialog()
                .title(fl!("file-pin-unavailable"))
                .body(fl!(
                    "file-pin-unavailable-description",
                    path = favorite
                        .path_opt()
                        .map_or_else(String::new, |path| path.display().to_string())
                ))
                .primary_action(
                    widget::button::suggested(fl!("file-pin-choose"))
                        .on_press(Message::DialogComplete),
                )
                .secondary_action(
                    widget::button::standard(fl!("keep")).on_press(Message::DialogCancel),
                )
                .control(
                    widget::button::destructive(fl!("remove-from-sidebar"))
                        .on_press(Message::RemoveFilePin(favorite.clone())),
                ),
        };
        Some(dialog.into())
    }

    fn footer(&self) -> Option<Element<'_, Message>> {
        if self.progress_operations.is_empty() {
            return None;
        }

        let cosmic_theme::Spacing {
            space_xs, space_s, ..
        } = theme::spacing();

        let mut title = String::new();
        let mut total_progress = 0.0;
        let mut count = 0;
        let mut waiting = 0;
        let mut all_paused = true;
        for id in &self.progress_operations {
            let Some((op, controller)) = self.pending_operations.get(id) else {
                continue;
            };
            if self.dialog_pages.waiting_for_conflict(*id) {
                waiting += 1;
                continue;
            }
            all_paused &= controller.is_paused();
            let progress = controller.progress();
            if title.is_empty() {
                title = op.pending_text(progress, controller.state());
            }
            total_progress += progress;
            count += 1;
        }
        let running = count;
        if running == 0 && waiting == 0 {
            return None;
        }
        // Adjust the progress bar so it does not jump around when operations finish
        for id in &self.progress_operations {
            if self.complete_operations.contains_key(id) {
                total_progress += 1.0;
                count += 1;
            }
        }
        let finished = count - running;
        total_progress /= count.max(1) as f32;
        if running >= 1 && (running > 1 || finished > 0) {
            if finished > 0 {
                title = fl!(
                    "operations-running-finished",
                    running = running,
                    finished = finished,
                    percent = ((total_progress * 100.0) as i32)
                );
            } else {
                title = fl!(
                    "operations-running",
                    running = running,
                    percent = ((total_progress * 100.0) as i32)
                );
            }
        }

        //TODO: get height from theme?
        let progress_bar_height = Length::Fixed(4.0);
        let progress_bar = widget::determinate_linear(total_progress)
            .width(Length::Fill)
            .girth(progress_bar_height);

        let progress_row = if running == 0 {
            widget::row::with_capacity(2).push(widget::space::horizontal())
        } else {
            widget::row::with_children([
                progress_bar.into(),
                if all_paused {
                    widget::tooltip(
                        widget::button::icon(icon::from_name("media-playback-start-symbolic"))
                            .on_press(Message::PendingPauseAll(false))
                            .padding(8),
                        widget::text::body(fl!("resume")),
                        widget::tooltip::Position::Top,
                    )
                    .into()
                } else {
                    widget::tooltip(
                        widget::button::icon(icon::from_name("media-playback-pause-symbolic"))
                            .on_press(Message::PendingPauseAll(true))
                            .padding(8),
                        widget::text::body(fl!("pause")),
                        widget::tooltip::Position::Top,
                    )
                    .into()
                },
            ])
        }
        .push(widget::tooltip(
            widget::button::icon(icon::from_name("window-close-symbolic"))
                .on_press(Message::PendingCancelAll)
                .padding(8),
            widget::text::body(fl!("cancel")),
            widget::tooltip::Position::Top,
        ))
        .align_y(Alignment::Center);
        let mut content = widget::column::with_capacity(5).push(progress_row);
        if running > 0 {
            content = content.push(widget::text::body(title));
        }
        if waiting > 0 {
            content = content.push(widget::text::body(fl!(
                "operations-waiting-for-conflict",
                count = waiting
            )));
        }
        let container = widget::layer_container(
            content.extend([
                widget::space::vertical().height(space_s).into(),
                widget::row::with_children([
                    widget::button::link(fl!("details"))
                        .on_press(Message::ToggleContextPage(ContextPage::EditHistory))
                        .padding(0)
                        .trailing_icon(true)
                        .into(),
                    widget::space::horizontal().into(),
                    widget::button::standard(fl!("dismiss"))
                        .on_press(Message::PendingDismiss)
                        .into(),
                ])
                .align_y(Alignment::Center)
                .into(),
            ]),
        )
        .padding([8, space_xs])
        .layer(cosmic_theme::Layer::Primary);

        Some(container.into())
    }

    fn header_start(&self) -> Vec<Element<'_, Self::Message>> {
        vec![menu::menu_bar(
            &self.core,
            self.tab_model.active_data::<Tab>(),
            &self.config,
            &self.modifiers,
            &self.key_binds,
            self.clipboard_has_content(),
            !self.closed_tabs.is_empty(),
        )]
    }

    fn header_end(&self) -> Vec<Element<'_, Self::Message>> {
        let mut elements = Vec::with_capacity(2);

        if let Some(term) = self.search_get() {
            if self.core.is_condensed() {
                elements.push(tab::search_header_button(Some(Message::SearchClear), true));
            } else {
                elements.push(
                    widget::text_input::search_input(fl!("search-input"), term)
                        .width(Length::Fixed(240.0))
                        .id(self.search_id.clone())
                        .on_clear(Message::SearchClear)
                        .on_input(Message::SearchInput)
                        .on_focus(Message::SearchInputFocus(true))
                        .on_unfocus(Message::SearchInputFocus(false))
                        .on_submit(|_| Message::SearchSubmit)
                        .into(),
                );
            }
        } else {
            let available = self
                .tab_model
                .active_data::<Tab>()
                .is_some_and(|tab| tab.location.search_scope().is_some());
            elements.push(tab::search_header_button(
                available.then_some(Message::SearchActivate),
                false,
            ));
        }

        if let Some(tab) = self.tab_model.active_data::<Tab>()
            && tab.can_filter_folder()
        {
            elements.push(
                widget::button::text(fl!("folder-filter"))
                    .id(widget::Id::new("folder-filter-button"))
                    .class(if tab.folder_filter_active() {
                        theme::Button::Suggested
                    } else {
                        theme::Button::Text
                    })
                    .on_press(Message::TabMessage(
                        None,
                        tab::Message::FolderFilterActivate,
                    ))
                    .into(),
            );
        }

        elements
    }

    /// Creates a view after each update.
    fn view(&self) -> Element<'_, Self::Message> {
        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();

        let mut tab_column = widget::column::with_capacity(4);

        if self.core.is_condensed()
            && let Some(term) = self.search_get()
        {
            tab_column = tab_column.push(
                widget::container(
                    widget::text_input::search_input(fl!("search-input"), term)
                        .width(Length::Fill)
                        .id(self.search_id.clone())
                        .on_clear(Message::SearchClear)
                        .on_input(Message::SearchInput)
                        .on_focus(Message::SearchInputFocus(true))
                        .on_unfocus(Message::SearchInputFocus(false))
                        .on_submit(|_| Message::SearchSubmit),
                )
                .padding(space_xxs),
            );
        }

        let app_mode = matches!(self.mode, Mode::App);
        if self.tab_model.len() > 1 || (app_mode && self.tab_model.len() == 1) {
            let mut tab_row = widget::row::with_capacity(3)
                .align_y(Alignment::Center)
                .spacing(space_xxs);
            if app_mode {
                tab_row = tab_row.push(
                    widget::button::text(fl!("new-tab"))
                        .leading_icon(icon::from_name("list-add-symbolic"))
                        .id(widget::Id::new("new-tab-button"))
                        .height(32.0)
                        .padding([0, space_xxs])
                        .on_press(Message::TabNew),
                );
                tab_row = tab_row.push(
                    widget::button::text(if self.split_panes.is_some() {
                        fl!("close-split-view")
                    } else {
                        fl!("split-view")
                    })
                    .class(if self.split_panes.is_some() {
                        theme::Button::Suggested
                    } else {
                        theme::Button::Text
                    })
                    .height(32.0)
                    .padding([0, space_xxs])
                    .on_press(Message::SplitToggle),
                );
            }
            let tabs = widget::tab_bar::horizontal(&self.tab_model)
                .button_height(32)
                .button_spacing(space_xxs)
                .ellipsize(text::Ellipsize::Middle(text::EllipsizeHeightLimit::Lines(
                    1,
                )))
                .enable_tab_drag(String::from("x-cosmic-files/tab-dnd"))
                .on_reorder(Message::ReorderTab)
                .tab_drag_threshold(25.)
                .on_activate(Message::TabActivate)
                .on_close(|entity| Message::TabClose(Some(entity)))
                .on_dnd_enter(Message::DndEnterTab)
                .on_dnd_leave(|_| Message::DndExitTab)
                .on_dnd_drop(|entity, data, action| Message::DndDropTab(entity, data, action))
                .drag_id(self.tab_drag_id);
            tab_column = tab_column.push(
                widget::container(tab_row.push(tabs))
                    .width(Length::Fill)
                    .padding([0, space_s]),
            );
        }

        let active = self.tab_model.active();
        if let Some(panes) = self.split_panes {
            let pane_button = |label: String, entity| {
                let label = if entity == active {
                    fl!("active-pane", pane = label)
                } else {
                    label
                };
                widget::button::text(label)
                    .class(if entity == active {
                        theme::Button::Suggested
                    } else {
                        theme::Button::Text
                    })
                    .on_press(Message::TabActivate(entity))
                    .into()
            };
            tab_column = tab_column.push(
                widget::row::with_children([
                    pane_button(fl!("left-pane"), panes.left),
                    pane_button(fl!("right-pane"), panes.right),
                    widget::button::text(fl!("swap-panes"))
                        .on_press(Message::SwapPanes)
                        .into(),
                ])
                .padding([space_xxs, space_s])
                .spacing(space_xxs),
            );
            if let Some(destination) = panes.other(active) {
                let selected = self.tab_model.active_data::<Tab>().map_or(0, |tab| {
                    tab.selected_items()
                        .filter(|item| item.path_opt().is_some())
                        .count()
                });
                let can_transfer = selected > 0
                    && self.resolved_tab(destination).is_some_and(|tab| {
                        tab.items_opt().is_some() && matches!(tab.location, Location::Path(_))
                    });
                let transfer = |move_files| {
                    can_transfer.then_some(Message::TransferToOtherPane {
                        source: active,
                        destination,
                        move_files,
                    })
                };
                tab_column = tab_column.push(
                    widget::row::with_children([
                        widget::button::text(fl!("copy-to-other-pane"))
                            .on_press_maybe(transfer(false))
                            .into(),
                        widget::button::text(fl!("move-to-other-pane"))
                            .on_press_maybe(transfer(true))
                            .into(),
                        widget::text::caption(fl!("pane-items-selected", count = selected))
                            .width(Length::Fill)
                            .into(),
                    ])
                    .align_y(Alignment::Center)
                    .padding([0, space_s])
                    .spacing(space_xxs),
                );
            }
            tab_column = tab_column.push(self.split_content(panes));
        } else if self
            .tab_model
            .data::<Tab>(active)
            .is_some_and(|tab| tab.search_status().is_some())
        {
            let pane = move |size: Size| self.pane_contents(active, Some(size.width));
            #[cfg(feature = "a11y")]
            let contents = crate::accessible_responsive::responsive(pane);
            #[cfg(not(feature = "a11y"))]
            let contents: Element<'_, Message> = widget::responsive(pane).into();
            tab_column = tab_column.push(contents);
        } else {
            tab_column = tab_column.push(self.pane_contents(active, None));
        }

        #[cfg(feature = "a11y")]
        if app_mode {
            let status = &self.operation_announcement;
            tab_column = tab_column.push(
                crate::mouse_area::MouseArea::new(widget::space::horizontal())
                    .a11y_status(status.id.clone(), status.visible_text.clone()),
            );
        }
        // The toaster is added on top of an empty element to ensure that it does not override context menus
        tab_column = tab_column.push(widget::toaster(&self.toasts, widget::space::horizontal()));

        let content: Element<_> = tab_column.into();

        // Uncomment to debug layout:
        //content.explain(cosmic::iced::Color::WHITE)
        content
    }

    fn view_window(&self, id: WindowId) -> Element<'_, Self::Message> {
        let content = match self.windows.get(&id) {
            Some(window) => match &window.kind {
                WindowKind::Desktop(entity) => {
                    let mut tab_column = widget::column::with_capacity(3);

                    let tab_view = match self.tab_model.data::<Tab>(*entity) {
                        Some(tab) => tab
                            .view(
                                &self.key_binds,
                                &window.modifiers,
                                self.clipboard_has_content(),
                                &self.config.context_actions,
                            )
                            .map(move |message| Message::TabMessage(Some(*entity), message)),
                        None => widget::space::vertical().into(),
                    };

                    tab_column = tab_column.push(tab_view);

                    // The toaster is added on top of an empty element to ensure that it does not override context menus
                    tab_column =
                        tab_column.push(widget::toaster(&self.toasts, widget::space::horizontal()));
                    return if let Some(margin) = self.margin.get(&id) {
                        if margin.0 >= 0. || margin.2 >= 0. {
                            tab_column = widget::column::with_children([
                                space::vertical().height(margin.0).into(),
                                tab_column.into(),
                                space::vertical().height(margin.2).into(),
                            ]);
                        }
                        if margin.1 >= 0. || margin.3 >= 0. {
                            Element::from(widget::row::with_children([
                                space::horizontal().width(margin.1).into(),
                                tab_column.into(),
                                space::horizontal().width(margin.3).into(),
                            ]))
                        } else {
                            tab_column.into()
                        }
                    } else {
                        tab_column.into()
                    };
                }
                WindowKind::DesktopViewOptions => self.desktop_view_options(),
                WindowKind::Dialogs(id) => match self.dialog() {
                    Some(element) => return widget::autosize::autosize(element, id.clone()).into(),
                    None => widget::space::horizontal().into(),
                },
                WindowKind::Preview(entity_opt, kind) => self
                    .preview(entity_opt, kind, false)
                    .map(|x| Message::TabMessage(*entity_opt, x)),
                WindowKind::FileDialog(..) => match &self.file_dialog_opt {
                    Some(dialog) => return dialog.view(id),
                    None => widget::text("Unknown window ID").into(),
                },
            },
            None => {
                //TODO: distinct views per monitor in desktop mode
                return self.view_main().map(|message| match message {
                    cosmic::Action::App(app) => app,
                    cosmic::Action::Cosmic(cosmic) => Message::Cosmic(cosmic),
                    cosmic::Action::Surface(action) => Message::Surface(action),
                    cosmic::Action::None => Message::None,
                });
            }
        };

        widget::container(widget::id_container(
            widget::scrollable(content),
            widget::Id::new("main container for files"),
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .class(theme::Container::WindowBackground)
        .into()
    }

    fn system_theme_update(
        &mut self,
        _keys: &[&'static str],
        _new_theme: &cosmic::cosmic_theme::Theme,
    ) -> Task<Self::Message> {
        self.update(Message::SystemThemeModeChange)
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        struct WatcherSubscription;
        struct TimeSubscription;
        #[cfg(all(
            not(feature = "desktop-applet"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        struct RecentsWatcherSubscription;

        let mut subscriptions = vec![
            //TODO: filter more events by window id
            event::listen_with(|event, status, window_id| match event {
                Event::Mouse(mouse::Event::ButtonPressed(button)) => match status {
                    event::Status::Ignored => Some(Message::Mouse(window_id, button)),
                    event::Status::Captured => None,
                },
                Event::Keyboard(KeyEvent::KeyPressed {
                    key,
                    physical_key,
                    modifiers,
                    text,
                    ..
                }) => match status {
                    event::Status::Ignored => {
                        Some(Message::Key(window_id, modifiers, key, physical_key, text))
                    }
                    event::Status::Captured if matches!(key, Key::Named(Named::F3 | Named::F6)) => {
                        Some(Message::Key(window_id, modifiers, key, physical_key, None))
                    }
                    event::Status::Captured => None,
                },
                Event::InputMethod(cosmic::iced::core::input_method::Event::Preedit(text, _)) => {
                    Some(Message::SearchPreedit(window_id, !text.is_empty()))
                }
                Event::InputMethod(
                    cosmic::iced::core::input_method::Event::Commit(_)
                    | cosmic::iced::core::input_method::Event::Closed,
                ) => Some(Message::SearchPreedit(window_id, false)),
                Event::Keyboard(KeyEvent::ModifiersChanged(modifiers)) => {
                    Some(Message::ModifiersChanged(window_id, modifiers))
                }
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                Event::Window(WindowEvent::Focused) => Some(Message::Focused(window_id)),
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                Event::Window(WindowEvent::Focused) => Some(Message::CheckClipboard),
                Event::Window(WindowEvent::CloseRequested) => Some(Message::WindowClose),
                Event::Window(WindowEvent::Opened { position: _, size }) => {
                    Some(Message::Size(window_id, size))
                }
                Event::Window(WindowEvent::Resized(s)) => Some(Message::Size(window_id, s)),
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                Event::PlatformSpecific(event::PlatformSpecific::Wayland(wayland_event)) => {
                    match wayland_event {
                        WaylandEvent::Output(output_event, output) => {
                            Some(Message::OutputEvent(output_event, output))
                        }
                        #[cfg(feature = "desktop")]
                        WaylandEvent::OverlapNotify(event, ..) => {
                            Some(Message::Overlap(window_id, event))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }),
            Config::subscription().map(|update| {
                if !update.errors.is_empty() {
                    log::info!(
                        "errors loading config {:?}: {:?}",
                        update.keys,
                        update.errors
                    );
                }
                Message::Config(update.config)
            }),
            cosmic_config::config_subscription::<_, TimeConfig>(
                TypeId::of::<TimeSubscription>(),
                TIME_CONFIG_ID.into(),
                1,
            )
            .map(|update| {
                if !update.errors.is_empty() {
                    log::info!(
                        "errors loading time config {:?}: {:?}",
                        update.keys,
                        update.errors
                    );
                }
                Message::TimeConfigChange(update.config)
            }),
            Subscription::run_with(TypeId::of::<WatcherSubscription>(), |_| {
                stream::channel(
                    100,
                    |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        let watcher_res = {
                            let mut output = output.clone();
                            new_debouncer(
                                time::Duration::from_millis(250),
                                Some(time::Duration::from_millis(250)),
                                move |events_res: notify_debouncer_full::DebounceEventResult| {
                                    match events_res {
                                        Ok(mut events) => {
                                            log::debug!("{events:?}");

                                            events.retain(|event| {
                                            match &event.kind {
                                                notify::EventKind::Access(_) => {
                                                    // Data not mutated
                                                    false
                                                }
                                                notify::EventKind::Modify(
                                                    notify::event::ModifyKind::Metadata(e),
                                                ) if (*e != notify::event::MetadataKind::Any
                                                    && *e
                                                        != notify::event::MetadataKind::WriteTime) =>
                                                {
                                                    // Data not mutated nor modify time changed
                                                    false
                                                }
                                                _ => true
                                            }
                                        });

                                            if !events.is_empty() {
                                                match futures::executor::block_on(async {
                                                    output.send(Message::NotifyEvents(events)).await
                                                }) {
                                                    Ok(()) => {}
                                                    Err(err) => {
                                                        log::warn!(
                                                            "failed to send notify events: {err:?}"
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            log::warn!("failed to watch files: {err:?}");
                                        }
                                    }
                                },
                            )
                        };

                        match watcher_res {
                            Ok(watcher) => {
                                match output
                                    .send(Message::NotifyWatcher(WatcherWrapper {
                                        watcher_opt: Some(watcher),
                                    }))
                                    .await
                                {
                                    Ok(()) => {}
                                    Err(err) => {
                                        log::warn!("failed to send notify watcher: {err:?}");
                                    }
                                }
                            }
                            Err(err) => {
                                log::warn!("failed to create file watcher: {err:?}");
                            }
                        }

                        std::future::pending().await
                    },
                )
            }),
            #[cfg(feature = "desktop")]
            Subscription::run(|| {
                stream::channel(
                    1,
                    |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        mime_app::watch(move || {
                            futures::executor::block_on(async {
                                _ = output.send(Message::ReloadMimeAppCache).await;
                            })
                        })
                        .await;

                        std::future::pending().await
                    },
                )
            }),
            #[cfg(all(
                not(feature = "desktop-applet"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            Subscription::run_with(TypeId::of::<RecentsWatcherSubscription>(), |_| {
                stream::channel(
                    1,
                    |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        let Some(recents_path) = recently_used_xbel::dir() else {
                            log::warn!(
                                "failed to watch recents changes: .recently_used.xbel does not exist"
                            );
                            return std::future::pending().await;
                        };

                        let watcher_res = new_debouncer(
                            time::Duration::from_millis(250),
                            Some(time::Duration::from_millis(250)),
                            move |event_res: notify_debouncer_full::DebounceEventResult| {
                                match event_res {
                                    Ok(events) => {
                                        // Programs differ in how they modify the recents file so the
                                        // rescan is triggered on any event but access.
                                        if events.iter().any(|event| {
                                            let kind = event.kind;
                                            kind.is_create()
                                                || kind.is_modify()
                                                || kind.is_remove()
                                                || kind.is_other()
                                        }) && let Err(e) = futures::executor::block_on(async {
                                            output.send(Message::RescanRecents).await
                                        }) {
                                            log::warn!(
                                                "open recents tabs need to be updated but sending message failed: {e:?}"
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "failed to watch recents file for changes: {e:?}"
                                        )
                                    }
                                }
                            },
                        );

                        match watcher_res {
                            Ok(mut watcher) => {
                                if let Err(e) = watcher
                                    .watch(&recents_path, notify::RecursiveMode::NonRecursive)
                                {
                                    log::warn!(
                                        "failed to add recents file `{}` to watcher: {}",
                                        recents_path.display(),
                                        e
                                    );
                                }

                                // Don't drop the watcher.
                                std::future::pending::<()>().await;
                            }
                            Err(e) => {
                                log::warn!("failed to create new watcher for recents file: {e:?}")
                            }
                        }

                        std::future::pending().await
                    },
                )
            }),
        ];

        if let Some(scroll_speed) = self.auto_scroll_speed {
            subscriptions.push(
                iced::time::every(time::Duration::from_millis(10))
                    .with(scroll_speed)
                    .map(|(scroll_speed, _)| Message::ScrollTab(scroll_speed)),
            );
        }

        if matches!(self.mode, Mode::App) {
            subscriptions.push(SavedSearchStore::subscription().map(Message::SavedSearchList));
        }
        subscriptions.extend(MOUNTERS.iter().map(|(key, mounter)| {
            mounter
                .subscription()
                .with(*key)
                .map(|(key, mounter_message)| match mounter_message {
                    MounterMessage::Items(items) => Message::MounterItems(key, items),
                    MounterMessage::MountResult(item, res) => Message::MountResult(key, item, res),
                    MounterMessage::NetworkAuth(uri, auth, auth_tx) => {
                        Message::NetworkAuth(key, uri, auth, auth_tx)
                    }
                    MounterMessage::NetworkResult(uri, res) => {
                        Message::NetworkResult(key, uri, res)
                    }
                    MounterMessage::TrashChanged => Message::RescanTrash,
                })
        }));

        if !self.pending_operations.is_empty() {
            //TODO: inhibit suspend/shutdown?

            if self.core.main_window_id().is_some() {
                // Force refresh the UI every 100ms while an operation is active.
                if self
                    .pending_operations
                    .values()
                    .any(|(_, controller)| !controller.is_paused())
                {
                    subscriptions.push(
                        cosmic::iced::time::every(Duration::from_millis(100))
                            .map(|_| Message::None),
                    );
                }
            } else {
                // Handle notification when window is closed and operations are in progress
                #[cfg(feature = "notify")]
                {
                    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
                    struct NotificationSubscription;
                    subscriptions.push(Subscription::run_with(
                        TypeId::of::<NotificationSubscription>(),
                        |_| {
                            stream::channel(
                                1,
                                move |mut msg_tx: futures::channel::mpsc::Sender<_>| async move {
                                    tokio::task::spawn_blocking(move || {
                                        match notify_rust::Notification::new()
                                            .summary(&fl!("notification-in-progress"))
                                            .timeout(notify_rust::Timeout::Never)
                                            .show()
                                        {
                                            Ok(notification) => {
                                                let _ = futures::executor::block_on(async {
                                                    msg_tx
                                                        .send(Message::Notification(Arc::new(
                                                            std::sync::Mutex::new(notification),
                                                        )))
                                                        .await
                                                });
                                            }
                                            Err(err) => {
                                                log::warn!("failed to create notification: {err}");
                                            }
                                        }
                                    })
                                    .await
                                    .unwrap();

                                    std::future::pending().await
                                },
                            )
                        },
                    ));
                }
            }
        }

        let mut selected_previews = Vec::new();
        match self.mode {
            Mode::App => {
                if self.core.window.show_context
                    && let ContextPage::Preview(entity_opt, PreviewKind::Selected) =
                        self.context_page
                {
                    selected_previews
                        .push(Some(entity_opt.unwrap_or_else(|| self.tab_model.active())));
                }
            }
            Mode::Desktop => {
                for window_kind in self.windows.values().map(|window| &window.kind) {
                    if let WindowKind::Preview(entity_opt, _) = window_kind {
                        selected_previews
                            .push(Some(entity_opt.unwrap_or_else(|| self.tab_model.active())));
                    }
                }
            }
        }

        subscriptions.extend(self.tab_model.iter().filter_map(|entity| {
            let tab = self.tab_model.data::<Tab>(entity)?;
            Some(
                tab.subscription_for_view(
                    selected_previews
                        .iter()
                        .any(|preview| preview.as_ref() == Some(entity).as_ref()),
                    entity == self.tab_model.active()
                        || matches!(self.mode, Mode::Desktop)
                        || (self.split_views_visible.get()
                            && self
                                .split_panes
                                .is_some_and(|panes| panes.other(entity).is_some())),
                )
                .with(entity)
                .map(|(entity, tab_msg)| Message::TabMessage(Some(entity), tab_msg)),
            )
        }));

        if let Some(dialog) = &self.file_dialog_opt {
            subscriptions.push(dialog.subscription());
        };

        Subscription::batch(subscriptions)
    }
}

fn tab_label_context<'a>(
    location: &Location,
    peers: impl Iterator<Item = &'a Location> + Clone,
) -> Option<String> {
    if let Location::Network(uri, ..) = location {
        let mut uri = url::Url::parse(uri).ok()?;
        uri.set_password(None).ok()?;
        uri.set_username("").ok()?;
        uri.set_query(None);
        uri.set_fragment(None);
        return Some(uri.to_string());
    }

    let parent = location.path_opt()?.parent()?;
    let peer_parents = peers
        .filter_map(|peer| peer.path_opt()?.parent())
        .filter(|peer| *peer != parent);
    let mut components = parent.components().rev();
    let mut suffix = PathBuf::from(components.next()?.as_os_str());
    for component in components {
        if peer_parents.clone().all(|peer| !peer.ends_with(&suffix)) {
            break;
        }
        suffix = Path::new(component.as_os_str()).join(suffix);
    }
    Some(suffix.display().to_string())
}

#[cfg(test)]
mod tab_label_tests {
    use super::*;

    #[test]
    fn tab_label_uses_only_the_parent_components_needed_to_tell_tabs_apart() {
        let locations = [
            Location::Path("/work/release/project/src".into()),
            Location::Path("/work/test/project/src".into()),
            Location::Path("/work/experimental/src".into()),
        ];

        for (location, expected) in
            locations
                .iter()
                .zip(["release/project", "test/project", "experimental"])
        {
            assert_eq!(
                tab_label_context(location, locations.iter()).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn tab_label_can_distinguish_searches_in_same_named_folders() {
        let searched = |path: &str| {
            Location::Search(
                SearchLocation::Path(path.into()),
                "report".into(),
                false,
                Instant::now(),
            )
        };
        let locations = [
            searched("/work/archive/docs"),
            searched("/work/current/docs"),
        ];

        assert_eq!(
            tab_label_context(&locations[0], locations.iter()).as_deref(),
            Some("archive")
        );
        assert_eq!(
            tab_label_context(&locations[1], locations.iter()).as_deref(),
            Some("current")
        );
    }

    #[test]
    fn network_tab_label_keeps_host_and_path_without_login_details() {
        let location = Location::Network(
            "sftp://operator:credential@example.test:2222/shared?token=hidden#fragment".into(),
            "shared".into(),
            None,
        );

        assert_eq!(
            tab_label_context(&location, std::iter::once(&location)).as_deref(),
            Some("sftp://example.test:2222/shared")
        );
    }
}

// Utilities to build a temporary file hierarchy for tests.
//
// Ideally, tests would use the cap-std crate which limits path traversal.
#[cfg(test)]
pub(crate) mod test_utils {
    use std::cmp::Ordering;
    use std::fs::File;
    use std::io::{self, Write};
    use std::iter;
    use std::path::Path;

    use log::{debug, trace};
    use tempfile::{TempDir, tempdir};

    use crate::config::{IconSizes, TabConfig, ThumbCfg};
    use crate::item::Item;

    use super::*;

    // Default number of files, directories, and nested directories for test file system
    pub const NUM_FILES: usize = 2;
    pub const NUM_HIDDEN: usize = 1;
    pub const NUM_DIRS: usize = 2;
    pub const NUM_NESTED: usize = 1;
    pub const NAME_LEN: usize = 5;

    /// Add `n` temporary files in `dir`
    ///
    /// Each file is assigned a numeric name from [0, n) with a prefix.
    pub fn file_flat_hier<D: AsRef<Path>>(dir: D, n: usize, prefix: &str) -> io::Result<Vec<File>> {
        let dir = dir.as_ref();
        (0..n)
            .map(|i| -> io::Result<File> {
                let name = format!("{prefix}{i}");
                let path = dir.join(&name);

                let mut file = File::create(path)?;
                file.write_all(name.as_bytes())?;

                Ok(file)
            })
            .collect()
    }

    // Random alphanumeric String of length `len`
    fn rand_string(len: usize) -> String {
        let mut rng = fastrand::Rng::new();
        iter::repeat_with(|| rng.alphanumeric()).take(len).collect()
    }

    /// Create a small, temporary file hierarchy.
    ///
    /// # Arguments
    ///
    /// * `files` - Number of files to create in temp directories
    /// * `hidden` - Number of hidden files to create
    /// * `dirs` - Number of directories to create
    /// * `nested` - Number of nested directories to create in new dirs
    /// * `name_len` - Length of randomized directory names
    pub fn simple_fs(
        files: usize,
        hidden: usize,
        dirs: usize,
        nested: usize,
        name_len: usize,
    ) -> io::Result<TempDir> {
        // Files created inside of a TempDir are deleted with the directory
        // TempDir won't leak resources as long as the destructor runs
        let root = tempdir()?;
        debug!("Root temp directory: {}", root.as_ref().display());
        trace!(
            "Creating {files} files and {hidden} hidden files in {dirs} temp dirs with {nested} nested temp dirs"
        );

        // All paths for directories and nested directories
        let paths = iter::repeat_with(|| {
            let root = root.as_ref();
            let current = rand_string(name_len);

            iter::once(root.join(&current)).chain(
                iter::repeat_with(move || {
                    let mut path = root.join(&current);
                    path.push(rand_string(name_len));
                    path
                })
                .take(nested),
            )
        })
        .take(dirs)
        .flatten();

        // Create directories from `paths` and add a few files
        for path in paths {
            fs::create_dir_all(&path)?;

            // Normal files
            file_flat_hier(&path, files, "")?;
            // Hidden files
            file_flat_hier(&path, hidden, ".")?;

            for entry in path.read_dir()? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    trace!("Created file: {}", entry.path().display());
                }
            }
        }

        Ok(root)
    }

    /// Empty file hierarchy
    pub fn empty_fs() -> io::Result<TempDir> {
        tempdir()
    }

    /// Sort files.
    ///
    /// Directories are placed before files.
    /// Files are lexically sorted.
    /// This is more or less copied right from the [Tab] code
    pub fn sort_files(a: &Path, b: &Path) -> Ordering {
        match (a.is_dir(), b.is_dir()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => LANGUAGE_SORTER.compare(
                a.file_name()
                    .expect("temp entries should have names")
                    .to_str()
                    .expect("temp entries should be valid UTF-8"),
                b.file_name()
                    .expect("temp entries should have names")
                    .to_str()
                    .expect("temp entries should be valid UTF-8"),
            ),
        }
    }

    /// Read directory entries from `path` and sort.
    pub fn read_dir_sorted(path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut entries: Vec<_> = path
            .read_dir()?
            .map(|maybe_entry| maybe_entry.map(|entry| entry.path()))
            .collect::<io::Result<_>>()?;
        entries.sort_by(|a, b| sort_files(a, b));

        Ok(entries)
    }

    /// Filter `path` for directories
    pub fn filter_dirs(path: &Path) -> io::Result<impl Iterator<Item = PathBuf> + use<>> {
        Ok(path.read_dir()?.filter_map(|entry| {
            entry.ok().and_then(|entry| {
                let path = entry.path();
                path.is_dir().then_some(path)
            })
        }))
    }

    // Filter `path` for files
    pub fn filter_files(path: &Path) -> io::Result<impl Iterator<Item = PathBuf> + use<>> {
        Ok(path.read_dir()?.filter_map(|entry| {
            entry.ok().and_then(|entry| {
                let path = entry.path();
                path.is_file().then_some(path)
            })
        }))
    }

    /// Boiler plate for Tab tests
    pub fn tab_click_new(
        files: usize,
        hidden: usize,
        dirs: usize,
        nested: usize,
        name_len: usize,
    ) -> io::Result<(TempDir, Tab)> {
        let fs = simple_fs(files, hidden, dirs, nested, name_len)?;
        let path = fs.path();

        // New tab with items
        let location = Location::Path(path.to_owned());
        let (parent_item_opt, items) = location.scan(IconSizes::default());
        let mut tab = Tab::new(
            location,
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.parent_item_opt = parent_item_opt;
        tab.set_items(items);

        // Ensure correct number of directories as a sanity check
        let items = tab.items_opt().expect("tab should be populated with Items");
        assert_eq!(NUM_DIRS, items.len());

        Ok((fs, tab))
    }

    /// Equality for [Path] and [Item].
    pub fn eq_path_item(path: &Path, item: &Item) -> bool {
        let name = path
            .file_name()
            .expect("temp entries should have names")
            .to_str()
            .expect("temp entries should be valid UTF-8");
        let is_dir = path.is_dir();

        // NOTE: I don't want to change `tab::hidden_attribute` to `pub(crate)` for
        // tests without asking
        #[cfg(not(target_os = "windows"))]
        let is_hidden = name.starts_with('.');

        #[cfg(target_os = "windows")]
        let is_hidden = {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 2;
            let metadata = path.metadata().expect("fetching file metadata");
            metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN == FILE_ATTRIBUTE_HIDDEN
        };

        name == item.name
            && is_dir == item.metadata.is_dir()
            && path == item.path_opt().expect("item should have path")
            && is_hidden == item.hidden
    }

    /// Asserts `tab`'s location changed to `path`
    pub fn assert_eq_tab_path(tab: &Tab, path: &Path) {
        // Paths should be the same
        let Some(tab_path) = tab.location.path_opt() else {
            panic!("Expected tab's location to be a path");
        };

        assert_eq!(
            path,
            tab_path,
            "Tab's path is {} instead of being updated to {}",
            tab_path.display(),
            path.display()
        );
    }

    /// Assert that tab's items are equal to a path's entries.
    pub fn assert_eq_tab_path_contents(tab: &Tab, path: &Path) {
        let Some(tab_path) = tab.location.path_opt() else {
            panic!("Expected tab's location to be a path");
        };

        // Tab items are sorted so paths from read_dir must be too
        let entries = read_dir_sorted(path).expect("should be able to read paths from temp dir");

        // Check lengths.
        // `items_opt` is optional and the directory at `path` may have zero entries
        // Therefore, this doesn't panic if `items_opt` is None
        let items_len = tab.items_opt().map(Vec::len).unwrap_or_default();
        assert_eq!(entries.len(), items_len);

        assert!(
            entries
                .into_iter()
                .zip(tab.items_opt().map_or([].as_slice(), Vec::as_slice))
                .all(|(a, b)| eq_path_item(&a, b)),
            "Path ({}) and Tab path ({}) don't have equal contents",
            path.display(),
            tab_path.display()
        );
    }
}
