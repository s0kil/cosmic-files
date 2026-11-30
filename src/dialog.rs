// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use cosmic::app::cosmic::Cosmic;
use cosmic::app::{Core, Task, context_drawer};
use cosmic::cosmic_config::ConfigSet;
use cosmic::iced::core::SmolStr;
use cosmic::iced::core::widget::operation;
use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::keyboard::key::Physical;
use cosmic::iced::keyboard::{Event as KeyEvent, Key, Modifiers};
use cosmic::iced::platform_specific::shell::{self as iced_winit, SurfaceIdWrapper};
use cosmic::iced::widget::scrollable;
use cosmic::iced::widget::scrollable::AbsoluteOffset;
use cosmic::iced::{
    self, Alignment, Event, Length, Size, Subscription, event, mouse, stream, window,
};
use cosmic::widget::menu::key_bind::Modifier;
use cosmic::widget::menu::{Action as MenuAction, KeyBind};
use cosmic::widget::{self, Operation, segmented_button};
use cosmic::{Application, ApplicationExt, Element, cosmic_config, cosmic_theme, executor, theme};
use mime_guess::{Mime, mime};
use notify_debouncer_full::notify::{self, RecommendedWatcher};
use notify_debouncer_full::{DebouncedEvent, Debouncer, RecommendedCache, new_debouncer};
use recently_used_xbel::update_recently_used;
use rustc_hash::{FxHashMap, FxHashSet};
use std::any::TypeId;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{self, Instant};
use std::{env, fmt, fs};

use crate::app::{Action, ContextPage, Message as AppMessage, PreviewItem, PreviewKind};
use crate::config::{
    Config, DialogConfig, State, TIME_CONFIG_ID, ThumbCfg, TimeConfig, TypeToSearch,
};
use crate::item::{FsKind, Item, SearchItem, folder_icon_symbolic};
use crate::key_bind::key_binds;
use crate::localize::LANGUAGE_SORTER;
use crate::location::{Location, ScannedLocation};
use crate::mounter::{MOUNTERS, MounterItem, MounterItems, MounterKey, MounterMessage};
use crate::storage::{SidebarStorage, StorageRequests, reconcile_watcher, watcher_metadata_paths};
use crate::tab::{self, HeadingOptions, Tab};
use crate::trash::TrashItemSize;
use crate::zoom::{zoom_in_view, zoom_out_view, zoom_to_default};
use crate::{fl, home_dir, menu, mime_icon};

#[derive(Clone, Debug)]
pub struct DialogMessage(cosmic::Action<Message>);

#[derive(Clone, Debug)]
pub enum DialogResult {
    Cancel,
    Open(Vec<PathBuf>),
}

#[derive(Clone, Debug)]
pub enum DialogKind {
    OpenFile,
    OpenFolder,
    OpenMultipleFiles,
    OpenMultipleFolders,
    SaveFile { filename: String },
}

impl DialogKind {
    pub fn title(&self) -> String {
        match self {
            Self::OpenFile => fl!("open-file"),
            Self::OpenFolder => fl!("open-folder"),
            Self::OpenMultipleFiles => fl!("open-multiple-files"),
            Self::OpenMultipleFolders => fl!("open-multiple-folders"),
            Self::SaveFile { .. } => fl!("save-file"),
        }
    }

    pub fn accept_label(&self) -> String {
        match self {
            Self::SaveFile { .. } => fl!("save"),
            _ => fl!("open"),
        }
    }

    pub const fn is_dir(&self) -> bool {
        matches!(self, Self::OpenFolder | Self::OpenMultipleFolders)
    }

    pub const fn multiple(&self) -> bool {
        matches!(self, Self::OpenMultipleFiles | Self::OpenMultipleFolders)
    }

    pub const fn save(&self) -> bool {
        matches!(self, Self::SaveFile { .. })
    }
}

#[derive(Clone, Debug)]
pub struct DialogChoiceOption {
    pub id: String,
    pub label: String,
}

impl AsRef<str> for DialogChoiceOption {
    fn as_ref(&self) -> &str {
        &self.label
    }
}

#[derive(Clone, Debug)]
pub enum DialogChoice {
    CheckBox {
        id: String,
        label: String,
        value: bool,
    },
    ComboBox {
        id: String,
        label: String,
        options: Vec<DialogChoiceOption>,
        selected: Option<usize>,
    },
}

#[derive(Clone, Debug)]
pub enum DialogFilterPattern {
    Glob(String),
    Mime(String),
}

#[derive(Clone, Debug)]
pub struct DialogFilter {
    pub label: String,
    pub patterns: Vec<DialogFilterPattern>,
}

#[derive(Debug)]
pub(crate) struct DialogItemFilter {
    globs: Vec<glob::Pattern>,
    mimes: Vec<Mime>,
}

impl DialogItemFilter {
    fn new(filter: &DialogFilter) -> Self {
        let mut compiled = Self {
            globs: Vec::new(),
            mimes: Vec::new(),
        };
        for pattern in &filter.patterns {
            match pattern {
                DialogFilterPattern::Glob(value) => match glob::Pattern::new(value) {
                    Ok(pattern) => compiled.globs.push(pattern),
                    Err(error) => log::warn!("failed to parse dialog glob {value:?}: {error}"),
                },
                DialogFilterPattern::Mime(value) => match value.parse() {
                    Ok(mime) => compiled.mimes.push(mime),
                    Err(error) => log::warn!("failed to parse dialog MIME {value:?}: {error}"),
                },
            }
        }
        compiled
    }

    fn matches(&self, name: &str, mime: impl FnOnce() -> Mime) -> bool {
        if self.globs.iter().any(|glob| glob.matches(name)) {
            return true;
        }
        if self.mimes.is_empty() {
            return false;
        }

        let mime = mime();
        self.mimes.iter().any(|filter| {
            if filter.subtype() == mime::STAR {
                filter.type_() == mime.type_()
            } else {
                *filter == mime || mime_icon::is_mime_subclass_of(&mime, filter)
            }
        })
    }

    fn includes_item(&self, item: &Item) -> bool {
        item.metadata.is_dir() || self.matches(&item.name, || item.mime.clone())
    }

    pub(crate) fn includes_search(&self, item: &SearchItem) -> bool {
        match item {
            SearchItem::Path(path, name, metadata) => {
                metadata.is_dir()
                    || self.matches(name, || {
                        let remote = FsKind::new(metadata) != FsKind::Local;
                        mime_icon::mime_for_path(path, Some(metadata), remote)
                    })
            }
            SearchItem::Trash(entry, size) => {
                matches!(size, TrashItemSize::Entries(_))
                    || self.matches(&entry.name.to_string_lossy(), || {
                        mime_icon::mime_for_path(&entry.original_path, None, true)
                    })
            }
        }
    }
}

impl AsRef<str> for DialogFilter {
    fn as_ref(&self) -> &str {
        &self.label
    }
}

#[derive(Clone, Debug)]
pub struct DialogLabelSpan {
    pub text: String,
    pub underline: bool,
}

#[derive(Clone, Debug)]
pub struct DialogLabel {
    pub spans: Vec<DialogLabelSpan>,
    pub key_bind_opt: Option<KeyBind>,
}

impl<T: AsRef<str>> From<T> for DialogLabel {
    fn from(text: T) -> Self {
        let mut spans = Vec::<DialogLabelSpan>::new();
        let mut key_bind_opt = None;
        let mut next_underline = false;
        for c in text.as_ref().chars() {
            let underline = next_underline;
            next_underline = false;

            if c == '_' && !underline {
                next_underline = true;
                continue;
            }

            if underline && key_bind_opt.is_none() {
                key_bind_opt = Some(KeyBind {
                    modifiers: vec![Modifier::Alt],
                    key: Key::Character(c.to_lowercase().to_string().into()),
                });
            }

            if let Some(span) = spans.last_mut()
                && underline == span.underline
            {
                span.text.push(c);
                continue;
            }

            spans.push(DialogLabelSpan {
                text: String::from(c),
                underline,
            });
        }

        Self {
            spans,
            key_bind_opt,
        }
    }
}

impl<'a, M: Clone + 'static> From<&'a DialogLabel> for Element<'a, M> {
    fn from(label: &'a DialogLabel) -> Self {
        let mut iced_spans: Vec<cosmic::iced::core::text::Span<'_, ()>> =
            Vec::with_capacity(label.spans.len());
        for span in &label.spans {
            iced_spans.push(cosmic::iced::widget::span(&span.text).underline(span.underline));
        }
        cosmic::iced::widget::rich_text(iced_spans).into()
    }
}

pub struct DialogSettings {
    app_id: String,
    kind: DialogKind,
    path_opt: Option<PathBuf>,
}

impl DialogSettings {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn app_id(mut self, app_id: String) -> Self {
        self.app_id = app_id;
        self
    }

    pub fn kind(mut self, kind: DialogKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn path(mut self, path: PathBuf) -> Self {
        self.path_opt = Some(path);
        self
    }
}

impl Default for DialogSettings {
    fn default() -> Self {
        Self {
            app_id: App::APP_ID.to_string(),
            kind: DialogKind::OpenFile,
            path_opt: None,
        }
    }
}

pub struct Dialog<M> {
    cosmic: Cosmic<App>,
    mapper: fn(DialogMessage) -> M,
    on_result: Box<dyn Fn(DialogResult) -> M>,
}

impl<M: Send + 'static> Dialog<M> {
    pub fn new(
        dialog_settings: DialogSettings,
        mapper: fn(DialogMessage) -> M,
        on_result: impl Fn(DialogResult) -> M + 'static,
    ) -> (Self, Task<M>) {
        //TODO: only do this once somehow?
        crate::localize::localize();

        let (config_handler, config) = Config::load();
        let (state_handler, state) = State::load();

        let mut settings = window::Settings {
            decorations: false,
            exit_on_close_request: false,
            min_size: Some(Size::new(360.0, 180.0)),
            resizable: true,
            size: Size::new(1024.0, 640.0),
            transparent: true,
            ..Default::default()
        };

        #[cfg(target_os = "linux")]
        {
            settings.platform_specific.application_id = dialog_settings.app_id;
        }

        let (window_id, window_command) = window::open(settings);

        let mut core = Core::default();
        core.set_main_window_id(Some(window_id));
        let flags = Flags {
            kind: dialog_settings.kind,
            path_opt: dialog_settings
                .path_opt
                .and_then(|path| std::path::absolute(path).ok()),
            window_id,
            config_handler,
            config,
            state_handler,
            state,
        };

        let (cosmic, cosmic_command) = Cosmic::<App>::init((core, flags));
        (
            Self {
                cosmic,
                mapper,
                on_result: Box::new(on_result),
            },
            Task::batch([
                window_command.map(|_id| cosmic::action::none()),
                cosmic_command
                    .map(DialogMessage)
                    .map(move |message| cosmic::action::app(mapper(message))),
            ]),
        )
    }

    pub fn set_title(&mut self, title: impl Into<String>) -> Task<M> {
        let mapper = self.mapper;
        self.cosmic.app.title = title.into();
        self.cosmic
            .app
            .update_title()
            .map(DialogMessage)
            .map(move |message| cosmic::action::app(mapper(message)))
    }

    pub fn set_accept_label(&mut self, accept_label: impl AsRef<str>) {
        self.cosmic.app.accept_label = DialogLabel::from(accept_label);
    }

    pub fn choices(&self) -> &[DialogChoice] {
        &self.cosmic.app.choices
    }

    pub fn set_choices(&mut self, choices: impl Into<Vec<DialogChoice>>) {
        self.cosmic.app.choices = choices.into();
    }

    pub fn filters(&self) -> (&[DialogFilter], Option<usize>) {
        (&self.cosmic.app.filters, self.cosmic.app.filter_selected)
    }

    pub fn set_filters(
        &mut self,
        filters: impl Into<Vec<DialogFilter>>,
        filter_selected: Option<usize>,
    ) -> Task<M> {
        let mapper = self.mapper;
        self.cosmic.app.filters = filters.into();
        self.cosmic.app.filter_selected = filter_selected;
        self.cosmic.app.update_item_filter();
        self.cosmic
            .app
            .rescan_tab(None)
            .map(DialogMessage)
            .map(move |message| cosmic::action::app(mapper(message)))
    }

    pub fn subscription(&self) -> Subscription<M> {
        self.cosmic
            .subscription()
            .map(DialogMessage)
            .with(self.mapper)
            .map(|(mapper, message)| mapper(message))
    }

    pub fn update(&mut self, message: DialogMessage) -> Task<M> {
        let mapper = self.mapper;
        let command = self
            .cosmic
            .update(message.0)
            .map(DialogMessage)
            .map(move |message| cosmic::action::app(mapper(message)));
        if let Some(result) = self.cosmic.app.result_opt.take() {
            #[cfg(feature = "wayland")]
            if !self.cosmic.surface_views.is_empty() {
                log::debug!("waiting for surfaces to close...");
                let mut tasks = Vec::new();
                for id in self.cosmic.surface_views.iter() {
                    match id.1.1 {
                        SurfaceIdWrapper::Window(id) => {
                            tasks.push(window::close::<M>(id).discard());
                        }
                        SurfaceIdWrapper::LayerSurface(id) => {
                            tasks.push(iced_winit::wayland::commands::layer_surface::destroy_layer_surface::<M>(id).discard());
                        }
                        SurfaceIdWrapper::Popup(id) => {
                            tasks.push(
                                iced_winit::wayland::commands::popup::destroy_popup::<M>(id)
                                    .discard(),
                            );
                        }
                        SurfaceIdWrapper::Subsurface(id) => {
                            tasks.push(
                                iced_winit::wayland::commands::subsurface::destroy_subsurface::<M>(
                                    id,
                                )
                                .discard(),
                            );
                        }
                        _ => {}
                    }
                }
                let on_result_message = (self.on_result)(result);

                tasks.push(Task::future(async move {
                    cosmic::action::app(on_result_message)
                }));
                tasks.push(command);
                return Task::batch(tasks);
            }
            let on_result_message = (self.on_result)(result);

            Task::batch([
                command,
                Task::future(async move { cosmic::action::app(on_result_message) }),
            ])
        } else {
            command
        }
    }

    pub fn view(&self, window_id: window::Id) -> Element<'_, M> {
        self.cosmic
            .view(window_id)
            .map(DialogMessage)
            .map(self.mapper)
    }

    pub const fn window_id(&self) -> window::Id {
        self.cosmic.app.flags.window_id
    }

    #[cfg(feature = "wayland")]
    pub fn contains_surface(&self, id: &window::Id) -> bool {
        self.cosmic.surface_views.contains_key(id)
    }
}

#[derive(Clone, Debug)]
enum DialogPage {
    NewFolder {
        parent: PathBuf,
        name: String,
        kind: Option<PathKind>,
    },
    Replace {
        location: Location,
        filename: String,
        cancel_id: widget::Id,
    },
    PathError(String),
}

#[derive(Clone, Debug)]
enum PathKind {
    Directory,
    File,
    Missing,
    Unavailable(String),
}

impl PathKind {
    fn read(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => Self::Directory,
            Ok(_) => Self::File,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            Err(error) => Self::Unavailable(format!("{}: {error}", path.display())),
        }
    }
}

fn valid_folder_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/')
}

#[derive(Clone, Debug)]
enum OpenSelection {
    Accept(Vec<PathBuf>),
    Navigate(PathBuf),
    Reject,
}

#[derive(Clone, Debug)]
struct Flags {
    kind: DialogKind,
    path_opt: Option<PathBuf>,
    window_id: window::Id,
    #[allow(dead_code)]
    config_handler: Option<cosmic_config::Config>,
    config: Config,
    state_handler: Option<cosmic_config::Config>,
    state: State,
}

/// Messages that are used specifically by our [`App`].
#[derive(Clone, Debug)]
enum Message {
    None,
    Cancel,
    Choice(usize, usize),
    Config(Config),
    DialogCancel,
    DialogComplete,
    FolderName(String),
    FolderNameChecked(u64, PathBuf, String, Option<PathKind>),
    FolderCreated(u64, Location, PathBuf, Option<Result<(), String>>),
    Filename(String),
    Filter(usize),
    Key(Modifiers, Key, Physical, Option<SmolStr>),
    ModifiersChanged(Modifiers),
    MounterItems(MounterKey, MounterItems),
    Mouse(window::Id, mouse::Button),
    NewFolder,
    NotifyEvents(Vec<DebouncedEvent>),
    NotifyWatcher(WatcherWrapper),
    WatcherUpdated(WatcherWrapper, FxHashSet<PathBuf>),
    FavoriteType(PathBuf, u64, bool),
    Open,
    OpenChecked(u64, Location, Vec<PathBuf>, Option<OpenSelection>),
    RevealInParent,
    Preview,
    Save(bool),
    SaveChecked(u64, Location, String, bool, Option<PathKind>),
    ScrollTab(i16),
    SearchActivate,
    SearchActivateWithFocus(Location, Option<widget::Id>),
    SearchClear,
    SearchInput(String),
    SearchSubmit,
    SearchInputFocus(bool),
    SearchPreedit(window::Id, bool),
    Surface(cosmic::surface::Action<Message>),
    #[allow(clippy::enum_variant_names)]
    TabMessage(tab::Message),
    TabRescan(u64, Location, ScannedLocation, Option<Vec<PathBuf>>),
    TabView(tab::View),
    TimeConfigChange(TimeConfig),
    ToggleFoldersFirst,
    ToggleShowHidden,
    ZoomDefault,
    ZoomIn,
    ZoomOut,
}

impl From<AppMessage> for Message {
    fn from(app_message: AppMessage) -> Self {
        match app_message {
            AppMessage::None => Self::None,
            AppMessage::Preview(_entity_opt) => Self::Preview,
            AppMessage::SearchActivate => Self::SearchActivate,
            AppMessage::OpenItemLocation(_) => Self::RevealInParent,
            AppMessage::ScrollTab(scroll_speed) => Self::ScrollTab(scroll_speed),
            AppMessage::TabMessage(_entity_opt, tab_message) => Self::TabMessage(tab_message),
            AppMessage::TabView(_entity_opt, view) => Self::TabView(view),
            AppMessage::ToggleFoldersFirst => Self::ToggleFoldersFirst,
            AppMessage::ToggleShowHidden => Self::ToggleShowHidden,
            AppMessage::ZoomDefault(_entity_opt) => Self::ZoomDefault,
            AppMessage::ZoomIn(_entity_opt) => Self::ZoomIn,
            AppMessage::ZoomOut(_entity_opt) => Self::ZoomOut,
            AppMessage::NewItem(_entity_opt, true) => Self::NewFolder,
            AppMessage::Surface(action) => Self::Surface(action.map(Self::from)),
            unsupported => {
                log::warn!("{unsupported:?} not supported in dialog mode");
                Self::None
            }
        }
    }
}

pub struct MounterData(MounterKey, MounterItem);

struct WatcherWrapper {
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

/// The [`App`] stores application-specific state.
struct App {
    core: Core,
    flags: Flags,
    title: String,
    accept_label: DialogLabel,
    choices: Vec<DialogChoice>,
    context_page: ContextPage,
    dialog_pages: VecDeque<DialogPage>,
    path_requests: StorageRequests,
    dialog_text_input: widget::Id,
    filters: Vec<DialogFilter>,
    filter_selected: Option<usize>,
    filename_id: widget::Id,
    modifiers: Modifiers,
    mounter_items: FxHashMap<MounterKey, MounterItems>,
    nav_model: segmented_button::SingleSelectModel,
    sidebar_storage: SidebarStorage,
    initial_path_fallback: Option<(Location, PathBuf)>,
    result_opt: Option<DialogResult>,
    search_id: widget::Id,
    search_focused: bool,
    search_composing: bool,
    tab: Tab,
    key_binds: HashMap<KeyBind, Action>,
    watcher_opt: Option<(
        Debouncer<RecommendedWatcher, RecommendedCache>,
        FxHashSet<PathBuf>,
    )>,
    auto_scroll_speed: Option<i16>,
    type_select_prefix: String,
    type_select_last_key: Option<Instant>,
}

impl App {
    fn selected_paths(&self) -> Vec<PathBuf> {
        self.tab
            .selected_items()
            .filter_map(|item| item.path_opt().cloned())
            .collect()
    }

    fn button_view(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xxxs,
            space_xxs,
            space_xs,
            space_s,
            space_l,
            ..
        } = theme::spacing();
        let is_condensed = self.core().is_condensed();

        let mut col = widget::column::with_capacity(2).spacing(space_xxs);
        if let DialogKind::SaveFile { filename } = &self.flags.kind {
            col = col.push(
                widget::text_input("", filename)
                    .id(self.filename_id.clone())
                    .double_click_select_delimiter('.')
                    .on_input(Message::Filename)
                    .on_submit(|_| Message::Save(false)),
            );
        }

        let mut row = widget::row::with_capacity(
            usize::from(!self.filters.is_empty())
                + self.choices.len() * 2
                + if is_condensed { 0 } else { 3 },
        )
        .align_y(Alignment::Center)
        .spacing(space_xxs);
        if !self.filters.is_empty() {
            row = row.push(widget::dropdown(
                &self.filters,
                self.filter_selected,
                Message::Filter,
            ));
        }
        for (choice_i, choice) in self.choices.iter().enumerate() {
            match choice {
                DialogChoice::CheckBox { label, value, .. } => {
                    row = row.push(
                        widget::checkbox(*value)
                            .label(label)
                            .on_toggle(move |checked| {
                                Message::Choice(choice_i, usize::from(checked))
                            }),
                    );
                }
                DialogChoice::ComboBox {
                    label,
                    options,
                    selected,
                    ..
                } => {
                    row = row.push(widget::text::heading(label));
                    row = row.push(widget::dropdown(options, *selected, move |option_i| {
                        Message::Choice(choice_i, option_i)
                    }));
                }
            }
        }

        if is_condensed {
            col = col.push(row);
            row = widget::row::with_capacity(3)
                .align_y(Alignment::Center)
                .spacing(space_xxs);
        }
        row = row.push(widget::space::horizontal());
        row = row.push(widget::button::standard(fl!("cancel")).on_press(Message::Cancel));

        let mut has_selected = false;
        if let Some(items) = self.tab.items_opt() {
            for item in items {
                if item.state.selected {
                    has_selected = true;
                    break;
                }
            }
        }
        row = row.push(
            //TODO: easier way to create buttons with rich text
            widget::button::custom(
                widget::row::with_children([Element::from(&self.accept_label)])
                    .padding([0, space_s])
                    .width(Length::Shrink)
                    .height(space_l)
                    .spacing(space_xxxs)
                    .align_y(Alignment::Center)
            )
            .padding(0)
            .on_press_maybe(if self.flags.kind.save() {
                if let DialogKind::SaveFile { filename } = &self.flags.kind {
                    (!filename.is_empty()).then_some(Message::Save(false))
                } else {
                    None
                }
            } else if has_selected || self.flags.kind.is_dir() {
                Some(Message::Open)
            } else {
                None
            })
            .class(widget::button::ButtonClass::Suggested)
            /*TODO: a11y feature: .label(&self.accept_label.text)*/
        );

        col = col.push(row);

        widget::layer_container(col)
            .layer(cosmic_theme::Layer::Primary)
            .padding([8, space_xs])
            .into()
    }

    fn preview<'a>(&'a self, kind: &'a PreviewKind) -> Element<'a, tab::Message> {
        let military_time = self.tab.config.military_time;
        let mut children = Vec::with_capacity(1);
        match kind {
            PreviewKind::Custom(PreviewItem(item)) => {
                children.push(item.preview_view(None, military_time));
            }
            PreviewKind::Location(location) => {
                if let Some(items) = self.tab.items_opt() {
                    for item in items {
                        if item.location_opt.as_ref() == Some(location) {
                            children.push(item.preview_view(None, military_time));
                            // Only show one property view to avoid issues like hangs when generating
                            // preview images on thousands of files
                            break;
                        }
                    }
                }
            }
            PreviewKind::Selected => {
                if let Some(items) = self.tab.items_opt() {
                    let preview_opt = {
                        let mut selected = items.iter().filter(|item| item.state.selected);

                        match (selected.next(), selected.next()) {
                            // At least two selected items
                            (Some(_), Some(_)) => Some(self.tab.multi_preview_view(None)),
                            // Exactly one selected item
                            (Some(item), None) => Some(item.preview_view(None, military_time)),
                            // No selected items
                            _ => None,
                        }
                    };

                    if let Some(preview) = preview_opt {
                        children.push(preview);
                    }

                    if children.is_empty()
                        && let Some(item) = &self.tab.parent_item_opt
                    {
                        children.push(item.preview_view(None, military_time));
                    }
                }
            }
        }
        widget::column::with_children(children).into()
    }

    fn rescan_tab(&mut self, selection_paths: Option<Vec<PathBuf>>) -> Task<Message> {
        let location = self.tab.location.clone();
        if matches!(location, Location::Search(..)) {
            return Task::none();
        }
        let request = self.tab.storage_scans.start();
        let id = request.id();
        let icon_sizes = self.tab.config.icon_sizes;
        let fallback = self
            .initial_path_fallback
            .as_ref()
            .filter(|(initial, _)| initial == &location)
            .map(|(_, fallback)| fallback.clone());
        #[cfg(feature = "gvfs")]
        let mounter_items = self.mounter_items.clone();
        Task::future(async move {
            let scan_location = location.clone();
            let Some(mut scanned) = request
                .run(&location, "dialog-scan", move || match fallback {
                    Some(fallback) => scan_location.scan_initial_path(icon_sizes, fallback),
                    None => scan_location.scan_for_tab(icon_sizes),
                })
                .await
            else {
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
            cosmic::action::app(Message::TabRescan(id, location, scanned, selection_paths))
        })
    }

    fn update_item_filter(&mut self) {
        let filter = self
            .filter_selected
            .and_then(|index| self.filters.get(index))
            .map(|filter| Arc::new(DialogItemFilter::new(filter)));
        self.tab.set_dialog_item_filter(filter);
    }

    fn search_get(&self) -> Option<&str> {
        match &self.tab.location {
            Location::Search(_, term, ..) => Some(term),
            _ => None,
        }
    }

    fn search_set(&mut self, term_opt: Option<String>) -> Task<Message> {
        let was_search = self.tab.search_status().is_some();
        let (entering_search, selection) = match term_opt {
            Some(term) => {
                let Some(scope) = self.tab.location.search_scope() else {
                    return Task::none();
                };
                self.tab.remember_search_origin(None);
                let location =
                    Location::Search(scope, term, self.tab.config.show_hidden, Instant::now());
                self.tab.change_location(&location, None);
                if !was_search {
                    self.search_focused = true;
                    self.search_composing = false;
                }
                (!was_search, None)
            }
            None => {
                let Some(selected) = self.tab.leave_search() else {
                    return Task::none();
                };
                self.search_focused = false;
                self.search_composing = false;
                (false, (!selected.is_empty()).then_some(selected))
            }
        };
        Task::batch([
            self.update_title(),
            self.update_watcher(),
            self.rescan_tab(selection),
            if entering_search {
                widget::text_input::focus(self.search_id.clone())
            } else {
                Task::none()
            },
        ])
    }

    fn update_config(&mut self) -> Task<Message> {
        self.core.window.show_context = self.flags.config.dialog.show_details;
        let config = self.flags.config.dialog_tab();
        self.tab.config.view = config.view;
        Task::batch([
            self.refresh_sidebar(false),
            self.update(Message::TabMessage(tab::Message::Config(config))),
        ])
    }

    fn with_dialog_config<F: Fn(&mut DialogConfig)>(&mut self, f: F) -> Task<Message> {
        let mut dialog = self.flags.config.dialog;
        f(&mut dialog);
        if dialog == self.flags.config.dialog {
            Task::none()
        } else {
            if let Some(config_handler) = &self.flags.config_handler {
                match self.flags.config.set_dialog(config_handler, dialog) {
                    Ok(_) => {}
                    Err(err) => {
                        log::warn!("failed to save config \"dialog\": {err}");
                    }
                }
            } else {
                self.flags.config.dialog = dialog;
                log::warn!("failed to save config \"dialog\": no config handler",);
            }
            self.update_config()
        }
    }

    fn activate_nav_model_location(&mut self, location: &Location) {
        let nav_bar_id = self.nav_model.iter().find(|&id| {
            self.nav_model
                .data::<Location>(id)
                .is_some_and(|l| l == location)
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
            .flags
            .config
            .favorites
            .iter()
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

    fn update_nav_model(&mut self) {
        let mut nav_model = segmented_button::ModelBuilder::default();

        if self.flags.config.show_recents {
            nav_model = nav_model.insert(|b| {
                b.text(fl!("recents"))
                    .icon(widget::icon::from_name("document-open-recent-symbolic"))
                    .data(Location::Recents)
            });
        }

        for favorite in &self.flags.config.favorites {
            if let Some(path) = favorite.path_opt() {
                let Some(name) = favorite.display_name() else {
                    continue;
                };
                let is_directory = self.sidebar_storage.is_directory(&path);
                nav_model = nav_model.insert(move |b| {
                    b.text(name.clone())
                        .icon(
                            widget::icon::icon(if is_directory {
                                folder_icon_symbolic(&path, 16)
                            } else {
                                widget::icon::from_name("text-x-generic-symbolic")
                                    .size(16)
                                    .handle()
                            })
                            .size(16),
                        )
                        .data(Location::Path(path.clone()))
                });
            }
        }

        // Collect all mounter items
        let mut nav_items = Vec::new();
        for (key, items) in &self.mounter_items {
            nav_items.extend(items.iter().map(|item| (*key, item)));
        }
        // Sort by name lexically
        nav_items.sort_unstable_by(|a, b| LANGUAGE_SORTER.compare(&a.1.name(), &b.1.name()));
        // Add items to nav model
        for (i, (key, item)) in nav_items.into_iter().enumerate() {
            nav_model = nav_model.insert(|mut b| {
                b = b.text(item.name()).data(MounterData(key, item.clone()));
                if let Some(path) = item.path() {
                    b = b.data(Location::Path(path));
                }
                if let Some(icon) = item.icon(true) {
                    b = b.icon(widget::icon::icon(icon).size(16));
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

        self.activate_nav_model_location(&self.tab.location.clone());
    }

    fn update_title(&mut self) -> Task<Message> {
        self.set_header_title(self.title.clone());
        self.set_window_title(self.title.clone(), self.flags.window_id)
    }

    fn update_watcher(&mut self) -> Task<Message> {
        let Some((watcher, old_paths)) = self.watcher_opt.take() else {
            // A pending update reconciles with the newest paths on delivery.
            return Task::none();
        };
        let new_paths = self.tab.location.path_opt().cloned().into_iter().collect();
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
    const APP_ID: &'static str = "com.system76.CosmicFilesDialog";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Creates the application, and optionally emits command on initialize.
    fn init(mut core: Core, flags: Self::Flags) -> (Self, Task<Message>) {
        core.window.context_is_overlay = false;
        core.window.show_close = false;
        core.window.show_maximize = false;
        core.window.show_minimize = false;

        let title = flags.kind.title();
        let accept_label = flags.kind.accept_label();

        let fallback = env::current_dir().unwrap_or_else(|_| home_dir());
        let location = Location::Path(flags.path_opt.clone().unwrap_or_else(|| fallback.clone()));
        let initial_path_fallback = flags
            .path_opt
            .as_ref()
            .map(|_| (location.clone(), fallback));

        let mut tab = Tab::new(
            location,
            flags.config.dialog_tab(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.mode = tab::Mode::Dialog(flags.kind.clone());
        (tab.sort_name, tab.sort_direction) = flags.state.dialog_sort_name;

        let key_binds = key_binds(&tab.mode);

        let mut mounter_items = FxHashMap::default();
        for (&key, mounter) in MOUNTERS.iter() {
            if let Some(items) = mounter.items(tab.config.icon_sizes) {
                mounter_items.insert(key, items);
            }
        }

        let mut app = Self {
            core,
            flags,
            title,
            accept_label: DialogLabel::from(accept_label),
            choices: Vec::new(),
            context_page: ContextPage::Preview(None, PreviewKind::Selected),
            dialog_pages: VecDeque::new(),
            path_requests: StorageRequests::default(),
            dialog_text_input: widget::Id::new("Dialog Text Input"),
            filters: Vec::new(),
            filter_selected: None,
            filename_id: widget::Id::new("Dialog Filename"),
            modifiers: Modifiers::empty(),
            mounter_items,
            nav_model: segmented_button::ModelBuilder::default().build(),
            result_opt: None,
            search_id: widget::Id::new("Dialog File Search"),
            search_focused: false,
            search_composing: false,
            tab,
            key_binds,
            watcher_opt: None,
            sidebar_storage: SidebarStorage::default(),
            initial_path_fallback,
            auto_scroll_speed: None,
            type_select_prefix: String::new(),
            type_select_last_key: None,
        };

        let commands = Task::batch([
            app.update_config(),
            app.update_title(),
            app.update_watcher(),
            app.rescan_tab(None),
        ]);

        (app, commands)
    }

    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Message>> {
        if !self.core.window.show_context {
            return None;
        }

        match &self.context_page {
            ContextPage::Preview(_, kind) => {
                let actions = self
                    .tab
                    .items_opt()
                    .and_then(|items| {
                        items
                            .iter()
                            .find(|item| item.state.selected)
                            .map(|item| item.preview_actions().map(Message::TabMessage))
                    })
                    .unwrap_or_else(|| widget::space::horizontal().into());
                Some(
                    context_drawer::context_drawer(
                        self.preview(kind).map(Message::TabMessage),
                        Message::Preview,
                    )
                    .actions(actions),
                )
            }
            _ => None,
        }
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();

        //TODO: should gallery view just be a dialog?
        if self.tab.gallery {
            return Some(
                widget::column::with_children([
                    self.tab.gallery_view().map(Message::TabMessage),
                    // Draw button row as part of the overlay
                    widget::container(self.button_view())
                        .width(Length::Fill)
                        .padding(space_xxs)
                        .class(theme::Container::WindowBackground)
                        .into(),
                ])
                .into(),
            );
        }

        let dialog_page = self.dialog_pages.front()?;

        let dialog = match dialog_page {
            DialogPage::NewFolder { name, kind, .. } => {
                let mut dialog = widget::dialog().title(fl!("create-new-folder"));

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
                    match kind {
                        Some(PathKind::Directory) => {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("folder-already-exists")));
                            None
                        }
                        Some(PathKind::File) => {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("file-already-exists")));
                            None
                        }
                        Some(PathKind::Missing) => {
                            if name.starts_with('.') {
                                dialog =
                                    dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                            }
                            Some(Message::DialogComplete)
                        }
                        Some(PathKind::Unavailable(error)) => {
                            dialog = dialog.tertiary_action(widget::text::body(error.as_str()));
                            None
                        }
                        None => None,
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
                            widget::text::body(fl!("folder-name")).into(),
                            widget::text_input("", name.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(Message::FolderName)
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::Replace {
                filename,
                cancel_id,
                ..
            } => widget::dialog()
                .title(fl!("replace-title", filename = filename.as_str()))
                .icon(widget::icon::from_name("dialog-question").size(64))
                .body(fl!("replace-warning"))
                .primary_action(
                    widget::button::destructive(fl!("replace")).on_press(Message::DialogComplete),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel"))
                        .id(cancel_id.clone())
                        .on_press(Message::DialogCancel),
                ),
            DialogPage::PathError(error) => widget::dialog()
                .title(fl!("failed"))
                .body(error.as_str())
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
        };

        Some(dialog.into())
    }

    fn footer(&self) -> Option<Element<'_, Message>> {
        Some(self.button_view())
    }

    fn header_end(&self) -> Vec<Element<'_, Message>> {
        let mut elements = Vec::with_capacity(3);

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
            let available = self.tab.location.search_scope().is_some();
            elements.push(tab::search_header_button(
                available.then_some(Message::SearchActivate),
                false,
            ));
        }

        if self.tab.can_filter_folder() {
            elements.push(
                widget::button::text(fl!("folder-filter"))
                    .id(widget::Id::new("folder-filter-button"))
                    .class(if self.tab.folder_filter_active() {
                        theme::Button::Suggested
                    } else {
                        theme::Button::Text
                    })
                    .on_press(Message::TabMessage(tab::Message::FolderFilterActivate))
                    .into(),
            );
        }

        if self.flags.kind.save() {
            elements.push(
                widget::button::icon(widget::icon::from_name("folder-new-symbolic"))
                    .on_press(Message::NewFolder)
                    .padding(8)
                    .into(),
            );
        }

        let show_details = match self.context_page {
            ContextPage::Preview(..) => self.core.window.show_context,
            _ => false,
        };
        elements
            .push(menu::dialog_menu(&self.tab, &self.key_binds, show_details).map(Message::from));

        elements
    }

    fn nav_bar(&self) -> Option<Element<'_, cosmic::Action<Self::Message>>> {
        if !self.core().nav_bar_active() {
            return None;
        }

        let nav_model = self.nav_model()?;

        let mut nav = cosmic::widget::nav_bar(nav_model, |entity| {
            cosmic::action::cosmic(cosmic::app::Action::NavBar(entity))
        })
        //TODO .on_close(|entity| cosmic::cosmic::action::app(Message::NavBarClose(entity)))
        .close_icon(
            widget::icon::from_name("media-eject-symbolic")
                .size(16)
                .icon(),
        )
        .into_container();

        if !self.core().is_condensed() {
            nav = nav.max_width(280);
        }

        Some(Element::from(
            nav.width(Length::Shrink).height(Length::Fill),
        ))
    }

    fn nav_model(&self) -> Option<&segmented_button::SingleSelectModel> {
        Some(&self.nav_model)
    }

    fn on_app_exit(&mut self) -> Option<Message> {
        self.result_opt = Some(DialogResult::Cancel);
        None
    }

    fn on_nav_select(&mut self, entity: segmented_button::Entity) -> Task<Message> {
        self.nav_model.activate(entity);
        if let Some(location) = self.nav_model.data::<Location>(entity) {
            let message = Message::TabMessage(tab::Message::Location(location.clone()));
            return self.update(message);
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

    fn on_escape(&mut self) -> Task<Message> {
        if self.tab.gallery {
            // Close gallery if open
            self.tab.gallery = false;
            return Task::none();
        }

        if self.tab.edit_location.is_some() {
            // Close location editing if enabled
            self.tab.edit_location = None;
            return Task::none();
        }

        if self.search_get().is_some() {
            if std::mem::take(&mut self.search_composing) {
                self.search_focused = true;
                return widget::text_input::focus(self.search_id.clone());
            }
            return self.search_set(None);
        }

        if self.tab.folder_filter_active() {
            return self.update(Message::TabMessage(tab::Message::FolderFilterClear));
        }

        let had_focused_button = self.tab.select_focus_id().is_some();
        if self.tab.select_none() {
            if had_focused_button {
                // Unfocus if there was a focused button
                return widget::button::focus(widget::Id::unique());
            }
            return Task::none();
        }

        // Close the dialog if the focused widget is the dialog's main text input instead of
        // unfocussing the widget.
        if let operation::Outcome::Some(focused) = operation::focusable::find_focused().finish()
            && self.dialog_text_input == focused
        {
            return self.update(Message::Cancel);
        }

        self.update(Message::Cancel)
    }

    /// Handle application events here.
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::None => {}
            Message::Cancel => {
                self.path_requests.cancel();
                self.tab
                    .update(tab::Message::SearchStop, Modifiers::empty());
                self.result_opt = Some(DialogResult::Cancel);
                return window::close(self.flags.window_id);
            }
            Message::Choice(choice_i, option_i) => {
                if let Some(choice) = self.choices.get_mut(choice_i) {
                    match choice {
                        DialogChoice::CheckBox { value, .. } => *value = option_i > 0,
                        DialogChoice::ComboBox {
                            options, selected, ..
                        } => {
                            if option_i < options.len() {
                                *selected = Some(option_i);
                            } else {
                                *selected = None;
                            }
                        }
                    }
                }
            }
            Message::Config(config) => {
                if config != self.flags.config {
                    log::info!("update config");
                    // Don't overwrite military time
                    let military_time = self.flags.config.tab.military_time;
                    self.flags.config = config;
                    self.flags.config.tab.military_time = military_time;
                    return self.update_config();
                }
            }
            Message::DialogCancel => {
                self.path_requests.cancel();
                self.dialog_pages.pop_front();
            }
            Message::DialogComplete => match self.dialog_pages.front().cloned() {
                Some(DialogPage::NewFolder {
                    parent,
                    name,
                    kind: Some(PathKind::Missing),
                }) if valid_folder_name(&name) => {
                    self.dialog_pages.pop_front();
                    let location = self.tab.location.clone();
                    let path = parent.join(name);
                    let request = self.path_requests.start();
                    let id = request.id();
                    return Task::perform(
                        async move {
                            let probe = path.clone();
                            let result = request
                                .run(
                                    &Location::Path(parent),
                                    "chooser-create-folder",
                                    move || {
                                        fs::create_dir(&probe).map_err(|error| {
                                            format!("{}: {error}", probe.display())
                                        })
                                    },
                                )
                                .await;
                            (location, path, result)
                        },
                        move |(location, path, result)| {
                            cosmic::action::app(Message::FolderCreated(id, location, path, result))
                        },
                    );
                }
                Some(DialogPage::Replace {
                    location, filename, ..
                }) => {
                    self.dialog_pages.pop_front();
                    if self.tab.location == location
                        && matches!(&self.flags.kind, DialogKind::SaveFile { filename: current } if current == &filename)
                    {
                        return self.update(Message::Save(true));
                    }
                }
                _ => {}
            },
            Message::FolderName(input) => {
                if let Some(DialogPage::NewFolder { parent, name, kind }) =
                    self.dialog_pages.front_mut()
                {
                    *name = input.clone();
                    *kind = None;
                    self.path_requests.cancel();
                    if valid_folder_name(&input) {
                        let parent = parent.clone();
                        let request = self.path_requests.start();
                        let id = request.id();
                        return Task::perform(
                            async move {
                                let path = parent.join(&input);
                                let kind = request
                                    .run(
                                        &Location::Path(parent.clone()),
                                        "chooser-folder-name",
                                        move || PathKind::read(&path),
                                    )
                                    .await;
                                (parent, input, kind)
                            },
                            move |(parent, name, kind)| {
                                cosmic::action::app(Message::FolderNameChecked(
                                    id, parent, name, kind,
                                ))
                            },
                        );
                    }
                }
            }
            Message::FolderNameChecked(id, parent, name, checked) => {
                if self.path_requests.complete(id)
                    && let Some(DialogPage::NewFolder {
                        parent: current_parent,
                        name: current_name,
                        kind,
                    }) = self.dialog_pages.front_mut()
                    && parent == *current_parent
                    && name == *current_name
                {
                    *kind = checked;
                }
            }
            Message::FolderCreated(id, location, path, result) => {
                if self.path_requests.complete(id)
                    && self.tab.location == location
                    && self.dialog_pages.is_empty()
                {
                    match result {
                        Some(Ok(())) => {
                            return self.update(Message::TabMessage(tab::Message::Location(
                                Location::Path(path),
                            )));
                        }
                        Some(Err(error)) => {
                            self.dialog_pages.push_back(DialogPage::PathError(error))
                        }
                        None => {}
                    }
                }
            }
            Message::Filename(new_filename) => {
                self.path_requests.cancel();
                // Select based on filename
                self.tab.select_name(&new_filename);

                if let DialogKind::SaveFile { filename } = &mut self.flags.kind {
                    *filename = new_filename;
                }
            }
            Message::Filter(filter_i) => {
                if filter_i < self.filters.len() {
                    self.filter_selected = Some(filter_i);
                } else {
                    self.filter_selected = None;
                }
                self.update_item_filter();
                return self.rescan_tab(None);
            }
            Message::Key(modifiers, key, physical_key, text) => {
                for (key_bind, action) in &self.key_binds {
                    if key_bind.matches(modifiers, &key, Some(&physical_key)) {
                        return self.update(Message::from(action.message()));
                    }
                }

                // Check key binds from accept label
                if let Some(key_bind) = &self.accept_label.key_bind_opt
                    && key_bind.matches(modifiers, &key, Some(&physical_key))
                {
                    return self.update(if self.flags.kind.save() {
                        Message::Save(false)
                    } else {
                        Message::Open
                    });
                }

                // Uncaptured keys with only shift modifiers go to the search or location box
                if !modifiers.logo()
                    && !modifiers.control()
                    && !modifiers.alt()
                    && matches!(key, Key::Character(_))
                    && let Some(text) = text
                {
                    match self.flags.config.type_to_search {
                        TypeToSearch::Recursive => {
                            let mut term = self.search_get().unwrap_or_default().to_string();
                            term.push_str(&text);
                            return self.search_set(Some(term));
                        }
                        TypeToSearch::EnterPath => {
                            let location = (self.tab.edit_location)
                                .as_ref()
                                .map_or_else(|| &self.tab.location, |x| &x.location);
                            // Try to add text to end of location
                            if let Some(path) = location.path_opt() {
                                let mut path_string = path.to_string_lossy().to_string();
                                path_string.push_str(&text);
                                self.tab.edit_location =
                                    Some(location.with_path(PathBuf::from(path_string)).into());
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

                            self.tab.select_by_prefix(&self.type_select_prefix);
                            if let Some(offset) = self.tab.select_focus_scroll() {
                                return scrollable::scroll_to(
                                    self.tab.scrollable_id.clone(),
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
            Message::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers;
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
                                unmounted.push(Location::Path(old_path));
                            }
                        }
                    }
                }

                // Go back to home in any tabs that were unmounted
                let mut commands = Vec::new();
                {
                    let home_location = Location::Path(home_dir());
                    if unmounted.contains(&self.tab.location) {
                        self.tab.change_location(&home_location, None);
                        commands.push(self.update_watcher());
                        commands.push(self.rescan_tab(None));
                    }
                }

                // Insert new items
                self.mounter_items.insert(mounter_key, mounter_items);

                // Update nav bar
                //TODO: this could change favorites IDs while they are in use
                commands.push(self.refresh_sidebar(true));

                return Task::batch(commands);
            }
            Message::Mouse(window_id, _button) => {
                // Close context menu when clicking outside.
                if self.core.main_window_id() == Some(window_id) {
                    return Task::none();
                }
            }
            Message::NewFolder => {
                if let Some(path) = self.tab.location.path_opt() {
                    self.path_requests.cancel();
                    self.dialog_pages.push_back(DialogPage::NewFolder {
                        parent: path.clone(),
                        name: String::new(),
                        kind: None,
                    });
                    return widget::text_input::focus(self.dialog_text_input.clone());
                }
            }
            Message::NotifyEvents(events) => {
                log::debug!("{events:?}");
                if let Some(path) = self.tab.location.path_opt() {
                    match watcher_metadata_paths(&events, path) {
                        Some(paths) if !paths.is_empty() => {
                            return self
                                .tab
                                .refresh_metadata(paths)
                                .map(|message| cosmic::action::app(Message::TabMessage(message)));
                        }
                        Some(_) => {}
                        None => return self.rescan_tab(None),
                    }
                }
            }
            Message::FavoriteType(path, id, is_dir) => {
                if self.sidebar_storage.record(&path, id, is_dir) {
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
            Message::Open => {
                if !self.dialog_pages.is_empty() {
                    return Task::none();
                }
                let selected = self.selected_paths();
                let location = self.tab.location.clone();
                let directory = self.flags.kind.is_dir();
                let paths = match (&location, selected.is_empty(), directory) {
                    (Location::Path(path), true, true) => vec![path.clone()],
                    (_, true, _) => return Task::none(),
                    (_, false, _) => selected.clone(),
                };
                let request = self.path_requests.start();
                let id = request.id();
                return Task::perform(
                    async move {
                        let selection = async {
                            for path in &paths {
                                let probe = path.clone();
                                let kind = request
                                    .clone()
                                    .run(&Location::Path(path.clone()), "chooser-open", move || {
                                        PathKind::read(&probe)
                                    })
                                    .await?;
                                match kind {
                                    PathKind::Directory if !directory && paths.len() == 1 => {
                                        return Some(OpenSelection::Navigate(path.clone()));
                                    }
                                    PathKind::Directory if directory => {}
                                    PathKind::File if !directory => {}
                                    _ => return Some(OpenSelection::Reject),
                                }
                            }
                            Some(OpenSelection::Accept(paths))
                        }
                        .await;
                        (location, selected, selection)
                    },
                    move |(location, selected, selection)| {
                        cosmic::action::app(Message::OpenChecked(id, location, selected, selection))
                    },
                );
            }
            Message::OpenChecked(id, location, selected, result) => {
                if self.path_requests.complete(id)
                    && self.tab.location == location
                    && self.dialog_pages.is_empty()
                    && self.selected_paths() == selected
                {
                    match result {
                        Some(OpenSelection::Navigate(path)) => {
                            return self.update(Message::TabMessage(tab::Message::Location(
                                Location::Path(path),
                            )));
                        }
                        Some(OpenSelection::Accept(paths)) => {
                            self.result_opt = Some(DialogResult::Open(paths));
                            let recents = if self.flags.config.show_recents && !selected.is_empty()
                            {
                                Task::perform(
                                    async move {
                                        let mut requests = StorageRequests::default();
                                        requests
                                            .start()
                                            .run_background(
                                                &Location::Recents,
                                                "chooser-recents",
                                                move || {
                                                    for path in selected {
                                                        let _ = update_recently_used(
                                                            &path,
                                                            Self::APP_ID.to_string(),
                                                            "cosmic-files".to_string(),
                                                            None,
                                                        );
                                                    }
                                                },
                                            )
                                            .await;
                                    },
                                    |()| cosmic::action::none(),
                                )
                            } else {
                                Task::none()
                            };
                            return Task::batch([window::close(self.flags.window_id), recents]);
                        }
                        _ => {}
                    }
                }
            }
            Message::Preview => {
                self.context_page = ContextPage::Preview(None, PreviewKind::Selected);
                return self.with_dialog_config(|config| {
                    config.show_details = !config.show_details;
                });
            }
            Message::Save(replace) => {
                if let DialogKind::SaveFile { filename } = &self.flags.kind
                    && !filename.is_empty()
                    && let Some(tab_path) = self.tab.location.path_opt()
                    && self.dialog_pages.is_empty()
                {
                    let filename = filename.clone();
                    let path = tab_path.join(&filename);
                    let location = self.tab.location.clone();
                    let request = self.path_requests.start();
                    let id = request.id();
                    return Task::perform(
                        async move {
                            let kind = request
                                .run(&Location::Path(path.clone()), "chooser-save", move || {
                                    PathKind::read(&path)
                                })
                                .await;
                            (location, filename, kind)
                        },
                        move |(location, filename, kind)| {
                            cosmic::action::app(Message::SaveChecked(
                                id, location, filename, replace, kind,
                            ))
                        },
                    );
                }
            }
            Message::SaveChecked(id, location, filename, replace, kind) => {
                if self.path_requests.complete(id)
                    && self.tab.location == location
                    && self.dialog_pages.is_empty()
                    && matches!(&self.flags.kind, DialogKind::SaveFile { filename: current } if current == &filename)
                    && let Some(tab_path) = location.path_opt()
                {
                    let path = tab_path.join(&filename);
                    match kind {
                        Some(PathKind::Directory) => {
                            return self.update(Message::TabMessage(tab::Message::Location(
                                Location::Path(path),
                            )));
                        }
                        Some(PathKind::File) if !replace => {
                            let cancel_id = widget::Id::unique();
                            self.dialog_pages.push_back(DialogPage::Replace {
                                location,
                                filename,
                                cancel_id: cancel_id.clone(),
                            });
                            return widget::button::focus(cancel_id);
                        }
                        Some(PathKind::File | PathKind::Missing) => {
                            self.result_opt = Some(DialogResult::Open(vec![path]));
                            return window::close(self.flags.window_id);
                        }
                        Some(PathKind::Unavailable(error)) => {
                            self.dialog_pages.push_back(DialogPage::PathError(error))
                        }
                        None => {}
                    }
                }
            }
            Message::ScrollTab(scroll_speed) => {
                return self.update(Message::TabMessage(tab::Message::ScrollTab(
                    f32::from(scroll_speed) / 10.0,
                )));
            }
            Message::SearchActivate => {
                if self.search_get().is_some() {
                    self.search_focused = true;
                    return widget::text_input::focus(self.search_id.clone());
                }
                let location = self.tab.location.clone();
                return tab::capture_search_focus().map(move |focused| {
                    cosmic::action::app(Message::SearchActivateWithFocus(location.clone(), focused))
                });
            }
            Message::SearchActivateWithFocus(location, focused) => {
                if self.tab.location == location
                    && self.search_get().is_none()
                    && self.tab.location.search_scope().is_some()
                {
                    self.tab.remember_search_origin(focused);
                    return self.search_set(Some(String::new()));
                }
            }
            Message::SearchClear => {
                self.search_composing = false;
                return self.search_set(None);
            }
            Message::SearchInput(input) => {
                let task = self.search_set(Some(input));
                self.tab.trace_search_input();
                return task;
            }
            Message::SearchSubmit => {
                if !self.search_composing {
                    return self.update(Message::TabMessage(tab::Message::SearchSubmit));
                }
            }
            Message::SearchInputFocus(focused) => {
                self.search_focused = focused && self.search_get().is_some();
            }
            Message::SearchPreedit(window, active) => {
                if self.flags.window_id == window {
                    self.search_composing =
                        active && self.search_focused && self.search_get().is_some();
                }
            }
            Message::RevealInParent => {
                if let Some(path) = self
                    .tab
                    .selected_locations()
                    .into_iter()
                    .find_map(Location::into_path_opt)
                    && let Some(parent) = path.parent()
                {
                    self.tab
                        .change_location(&Location::Path(parent.to_path_buf()), None);
                    return Task::batch([
                        self.update_title(),
                        self.update_watcher(),
                        self.rescan_tab(Some(vec![path])),
                    ]);
                }
            }
            Message::TabMessage(tab_message) => {
                let click_i_opt = self.tab.click_index(&tab_message);

                let tab_commands = self.tab.update(tab_message, self.modifiers);

                // Update filename box when anything is selected
                if let DialogKind::SaveFile { filename } = &mut self.flags.kind
                    && let Some(click_i) = click_i_opt
                    && let Some(items) = self.tab.items_opt()
                    && let Some(item) = items.get(click_i)
                    && item.state.selected
                    && !item.metadata.is_dir()
                {
                    filename.clone_from(&item.name);
                }

                let mut commands = Vec::new();
                for tab_command in tab_commands {
                    match tab_command {
                        tab::Command::Action(action) => {
                            commands.push(self.update(Message::from(action.message())));
                        }
                        tab::Command::ChangeLocation(_tab_title, _tab_path, selection_paths) => {
                            self.path_requests.cancel();
                            self.initial_path_fallback = None;
                            commands.push(Task::batch([
                                self.update_watcher(),
                                self.rescan_tab(selection_paths),
                            ]));
                        }
                        tab::Command::Surface(action) => {
                            let action = action.map(Message::TabMessage);
                            commands.push(self.update(Message::Surface(action)));
                        }
                        tab::Command::Iced(iced_command) => {
                            commands.push(iced_command.0.map(|tab_message| {
                                cosmic::action::app(Message::TabMessage(tab_message))
                            }));
                        }
                        tab::Command::OpenFile(_item_path) => {
                            if self.flags.kind.save() {
                                commands.push(self.update(Message::Save(false)));
                            } else {
                                commands.push(self.update(Message::Open));
                            }
                        }
                        tab::Command::Preview(kind) => {
                            self.context_page = ContextPage::Preview(None, kind);
                            commands.push(self.with_dialog_config(|config| {
                                config.show_details = true;
                            }));
                        }
                        tab::Command::WindowDrag => {
                            commands.push(window::drag(self.flags.window_id));
                        }
                        tab::Command::WindowToggleMaximize => {
                            commands.push(window::toggle_maximize(self.flags.window_id));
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
                        tab::Command::SetSort(_, heading_options, direction) => {
                            self.flags.state.dialog_sort_name = (heading_options, direction);
                            if let Some(state_handler) = self.flags.state_handler.as_ref()
                                && let Err(err) = state_handler.set::<&(HeadingOptions, bool)>(
                                    "dialog_sort_name",
                                    &self.flags.state.dialog_sort_name,
                                )
                            {
                                log::warn!("Failed to save dialog sort name: {err:?}");
                            }
                        }
                        unsupported => {
                            log::warn!("{unsupported:?} not supported in dialog mode");
                        }
                    }
                }
                return Task::batch(commands);
            }
            Message::TabRescan(id, requested_location, scanned, selection_paths) => {
                if requested_location == self.tab.location && self.tab.storage_scans.complete(id) {
                    if self
                        .initial_path_fallback
                        .as_ref()
                        .is_some_and(|(initial, _)| *initial == requested_location)
                    {
                        self.initial_path_fallback = None;
                    }
                    let ScannedLocation {
                        location,
                        ancestors,
                        title,
                        parent,
                        mut items,
                        error,
                        ..
                    } = scanned;
                    let location_changed = self.tab.location != location;
                    self.tab.apply_scan_location(location, ancestors, title);
                    self.tab.storage_error = error;
                    if let Some(filter) = self.tab.dialog_item_filter.as_ref() {
                        items.retain(|item| filter.includes_item(item));
                    }

                    // Select based on filename
                    if let DialogKind::SaveFile { filename } = &self.flags.kind {
                        for item in &mut items {
                            item.state.selected = &item.name == filename;
                        }
                    }

                    self.tab.parent_item_opt = parent;
                    self.tab.set_items(items);
                    let watcher = if location_changed {
                        self.activate_nav_model_location(&self.tab.location.clone());
                        self.update_watcher()
                    } else {
                        Task::none()
                    };

                    if let Some(mut selection_paths) = selection_paths {
                        if !self.flags.kind.multiple() {
                            selection_paths.truncate(1);
                        }
                        self.tab.select_paths(selection_paths);
                    }

                    let focus = if let Some(id) = self.tab.take_search_return_focus() {
                        iced::runtime::task::widget(operation::focusable::focus(id))
                    } else if let DialogKind::SaveFile { filename } = &self.flags.kind {
                        Task::batch([
                            widget::text_input::focus(self.filename_id.clone()),
                            widget::text_input::select_until_last(
                                self.filename_id.clone(),
                                filename,
                                '.',
                            ),
                        ])
                    } else {
                        widget::text_input::focus(self.filename_id.clone())
                    };
                    return Task::batch([watcher, focus]);
                }
            }
            Message::TabView(view) => {
                return self.with_dialog_config(|config| {
                    config.view = view;
                });
            }
            Message::TimeConfigChange(time_config) => {
                self.flags.config.tab.military_time = time_config.military_time;
                return self.update_config();
            }
            Message::ToggleFoldersFirst => {
                return self.with_dialog_config(|config| {
                    config.folders_first = !config.folders_first;
                });
            }
            Message::ToggleShowHidden => {
                return self.with_dialog_config(|config| {
                    config.show_hidden = !config.show_hidden;
                });
            }
            Message::ZoomDefault => {
                return self.with_dialog_config(|config| {
                    zoom_to_default(config.view, &mut config.icon_sizes);
                });
            }
            Message::ZoomIn => {
                return self.with_dialog_config(|config| {
                    zoom_in_view(config.view, &mut config.icon_sizes);
                });
            }
            Message::ZoomOut => {
                return self.with_dialog_config(|config| {
                    zoom_out_view(config.view, &mut config.icon_sizes);
                });
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
        }

        Task::none()
    }

    /// Creates a view after each update.
    fn view(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();

        let mut col = widget::column::with_capacity(2);

        if self.core.is_condensed()
            && let Some(term) = self.search_get()
        {
            col = col.push(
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

        if let Some(filter) = self.tab.folder_filter_view() {
            col = col.push(filter.map(Message::TabMessage));
        }
        if let Some(search) = self.tab.search_controls(None, Message::TabMessage, None) {
            col = col.push(search);
        }

        col = col.push(
            self.tab
                .view(&self.key_binds, &self.modifiers, false, &[])
                .map(Message::TabMessage),
        );

        col.into()
    }

    fn subscription(&self) -> Subscription<Message> {
        struct WatcherSubscription;
        struct TimeSubscription;
        let mut subscriptions = vec![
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
                        Some(Message::Key(modifiers, key, physical_key, text))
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
                    Some(Message::ModifiersChanged(modifiers))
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
                stream::channel(100, {
                    |mut output: futures::channel::mpsc::Sender<_>| async move {
                        let watcher_res = {
                            let mut output = output.clone();
                            new_debouncer(
                                time::Duration::from_millis(250),
                                Some(time::Duration::from_millis(250)),
                                move |events_res: notify_debouncer_full::DebounceEventResult| {
                                    match events_res {
                                        Ok(mut events) => {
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
                    }
                })
            }),
            self.tab
                .subscription(
                    self.core.window.show_context
                        && matches!(
                            self.context_page,
                            ContextPage::Preview(_, PreviewKind::Selected)
                        ),
                )
                .map(Message::TabMessage),
        ];

        if let Some(scroll_speed) = self.auto_scroll_speed {
            subscriptions.push(
                iced::time::every(time::Duration::from_millis(10))
                    .with(scroll_speed)
                    .map(|(scroll_speed, _)| Message::ScrollTab(scroll_speed)),
            );
        }

        subscriptions.extend(MOUNTERS.iter().map(|(key, mounter)| {
            mounter
                .subscription()
                .with(*key)
                .map(|(key, mounter_message)| {
                    if let MounterMessage::Items(items) = mounter_message {
                        Message::MounterItems(key, items)
                    } else {
                        log::warn!("{mounter_message:?} not supported in dialog mode");
                        Message::None
                    }
                })
        }));

        Subscription::batch(subscriptions)
    }
}

#[cfg(test)]
mod path_validation_tests {
    use super::*;

    fn save_chooser(path: &Path) -> App {
        App::init(
            Core::default(),
            Flags {
                kind: DialogKind::SaveFile {
                    filename: "previous".into(),
                },
                path_opt: Some(path.to_owned()),
                window_id: window::Id::unique(),
                config_handler: None,
                config: Config::default(),
                state_handler: None,
                state: State::default(),
            },
        )
        .0
    }

    #[test]
    fn late_folder_check_does_not_enable_creation_for_a_new_name() -> std::io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let parent = fixture.path().to_owned();
        let mut app = save_chooser(&parent);
        let _ = app.update(Message::NewFolder);
        let _ = app.update(Message::FolderName("previous".into()));
        let previous = app.path_requests.start().id();
        let _ = app.update(Message::FolderName("current".into()));
        let _ = app.update(Message::FolderNameChecked(
            previous,
            parent,
            "previous".into(),
            Some(PathKind::Missing),
        ));

        assert!(
            matches!(app.dialog_pages.front(), Some(DialogPage::NewFolder { name, kind: None, .. }) if name == "current")
        );
        let _ = app.update(Message::DialogComplete);
        assert!(app.dialog_pages.front().is_some());
        Ok(())
    }

    #[test]
    fn late_save_check_cannot_show_confirmation_for_a_previous_filename() -> std::io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let mut app = save_chooser(fixture.path());
        let location = app.tab.location.clone();
        let request = app.path_requests.start();
        let _ = app.update(Message::Filename("current".into()));
        let _ = app.update(Message::SaveChecked(
            request.id(),
            location,
            "previous".into(),
            false,
            Some(PathKind::File),
        ));

        assert!(request.is_canceled());
        assert!(app.dialog_pages.is_empty());
        assert!(app.result_opt.is_none());
        Ok(())
    }

    #[test]
    fn chooser_escape_finishes_preedit_then_search_then_the_dialog() -> std::io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let mut app = save_chooser(fixture.path());
        let window = app.flags.window_id;
        let _ = app.search_set(Some("committed".into()));
        let _ = app.update(Message::SearchPreedit(window, true));
        assert!(app.search_composing);

        let _ = app.on_escape();
        assert_eq!(app.search_get(), Some("committed"));
        assert!(app.result_opt.is_none());

        let _ = app.on_escape();
        assert!(app.search_get().is_none());
        assert!(app.result_opt.is_none());

        let _ = app.on_escape();
        assert!(matches!(app.result_opt, Some(DialogResult::Cancel)));
        Ok(())
    }
}
