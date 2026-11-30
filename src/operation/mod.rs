use compio::runtime::JoinError;
use cosmic::iced::futures::channel::mpsc::Sender;
use cosmic::iced::futures::{self, SinkExt, StreamExt, stream};
use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt::{self, Display, Formatter};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{Mutex as TokioMutex, mpsc};
use walkdir::WalkDir;
use zip::AesMode::Aes256;

use crate::app::{ArchiveType, DialogPage, Message};
use crate::config::IconSizes;
use crate::item::item_from_path;
use crate::spawn_detached::spawn_detached;
use crate::trash::{Trash, TrashExt, TrashItem};
use crate::{archive, fl};

mod guards;
pub use self::controller::{Controller, ControllerState};
pub use self::guards::SourceGuard;
pub mod controller;

pub use notifiers::*;
mod notifiers;

pub use self::reader::OpReader;
pub mod reader;

use self::recursive::{Context, Method};
pub mod recursive;

async fn handle_replace(
    msg_tx: Arc<TokioMutex<Sender<Message>>>,
    controller: Controller,
    file_from: PathBuf,
    file_to: PathBuf,
    can_apply_to_remaining: bool,
    can_replace: bool,
) -> ReplaceResult {
    let item_from = match item_from_path(file_from, IconSizes::default()) {
        Ok(ok) => Box::new(ok),
        Err(err) => {
            log::warn!("{err}");
            return ReplaceResult::Cancel;
        }
    };

    let item_to = match item_from_path(file_to, IconSizes::default()) {
        Ok(ok) => Box::new(ok),
        Err(err) => {
            log::warn!("{err}");
            return ReplaceResult::Cancel;
        }
    };

    let (tx, mut rx) = mpsc::channel(1);
    let sent = msg_tx
        .lock()
        .await
        .send(Message::DialogPush(
            DialogPage::Replace {
                request_id: cosmic::widget::Id::unique(),
                operation_id: controller.operation_id(),
                from: item_from,
                to: item_to,
                can_apply_to_remaining,
                apply_to_all: false,
                can_replace,
                tx,
            },
            None,
        ))
        .await;
    if sent.is_err() {
        return ReplaceResult::Cancel;
    }

    tokio::select! {
        biased;
        _ = controller.until_cancelled() => ReplaceResult::Cancel,
        reply = rx.recv() => reply.unwrap_or(ReplaceResult::Cancel),
    }
}

fn get_directory_name(file_name: &str) -> &str {
    // TODO: Chain with COMPOUND_EXTENSIONS once more formats are supported
    for ext in crate::archive::SUPPORTED_EXTENSIONS {
        if let Some(stripped) = file_name.strip_suffix(ext) {
            return stripped;
        }
    }
    file_name
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReplaceResult {
    Replace(bool),
    KeepBoth,
    Skip(bool),
    Cancel,
}

async fn copy_or_move(
    paths: Vec<PathBuf>,
    to: PathBuf,
    method: Method,
    msg_tx: &Arc<TokioMutex<Sender<Message>>>,
    controller: Controller,
) -> Result<OperationSelection, OperationError> {
    let msg_tx = msg_tx.clone();
    let controller_c = controller.clone();

    compio::runtime::spawn(async move {
        let controller = controller_c;
        log::info!(
            "{} {:?} to {}",
            match method {
                Method::Copy => "Copy",
                Method::Move { .. } => "Move",
            },
            paths,
            to.display()
        );

        let (paths, to) =
            compio::runtime::spawn_blocking(move || guards::validate_transfer_paths(paths, &to))
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|error| OperationError::from_err(error, &controller))?;

        let from_to_pairs_iter = paths.into_iter().filter_map(|from| {
            let destination = to.join(from.file_name()?);
            if guards::same_directory_entry(&from, &destination) {
                return matches!(method, Method::Copy)
                    .then(|| (from.clone(), copy_unique_path(&from, &to)));
            }
            Some((from, destination))
        });

        // A quick rename must never replace an object that appeared during
        // the batch or while another program was writing to the destination.
        let mut from_to_pairs = Vec::new();
        let mut context = Context::new(controller.clone());
        for (from, to) in from_to_pairs_iter {
            if let Err(state) = controller.check().await {
                return Err(
                    OperationError::from_state(state, &controller).with_selection(context.op_sel)
                );
            }
            if matches!(method, Method::Move { .. }) {
                let from_blocking = from.clone();
                let to_blocking = to.clone();
                let result = compio::runtime::spawn_blocking(move || {
                    guards::rename_without_replacing(&from_blocking, &to_blocking)
                })
                .await;
                let result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        return Err(wrap_compio_spawn_error(error).with_selection(context.op_sel));
                    }
                };
                if result.is_ok() {
                    context.protect_output(to.clone());
                    context.op_sel.ignored.push(from.clone());
                    context.op_sel.selected.push(to.clone());
                    context.op_sel.moved.push((from, to));
                    continue;
                }
            }
            from_to_pairs.push((from, to));
        }

        {
            let controller = controller.clone();
            context = context.on_progress(move |_op, progress| {
                let item_progress = match progress.total_bytes {
                    Some(total_bytes) => {
                        if total_bytes == 0 {
                            1.0
                        } else {
                            progress.current_bytes as f32 / total_bytes as f32
                        }
                    }
                    None => 0.0,
                };
                let total_progress =
                    (item_progress + progress.current_ops as f32) / progress.total_ops as f32;
                controller.set_progress(total_progress);
            });
        }

        {
            let msg_tx = msg_tx.clone();
            let controller = controller.clone();
            context = context.on_replace(move |op, conflict_count, can_replace| {
                let msg_tx = msg_tx.clone();
                Box::pin(handle_replace(
                    msg_tx,
                    controller.clone(),
                    op.from.clone(),
                    op.to.clone(),
                    conflict_count > 1,
                    can_replace,
                ))
            });
        }

        match context.recursive_copy_or_move(from_to_pairs, method).await {
            Ok(_) => Ok(context.op_sel),
            Err(error) => Err(error.with_selection(context.op_sel)),
        }
    })
    .await
    .map_err(wrap_compio_spawn_error)?
}

pub const SYNC_BATCH: usize = 64;

/// Sync file descriptor wrappers to disk.
pub async fn sync_to_disk(fds: Vec<(compio::fs::File, PathBuf)>) -> Result<(), SyncError> {
    // Sync files and dirs to disk.
    // Each future is attempted to be driven to conclusion which is why the results are collected
    // rather than using try_collect(). try_collect() short circuits.
    let errors: Vec<_> = stream::iter(fds.into_iter().map(|(fd, path)| async move {
        // See write(2) which recommends fsync before closing to ensure write errors propagate.
        if let Err(e) = fd.sync_all().await {
            // Slightly ugly because borrowck wants path to be cloned.
            return Some((e, path));
        }
        // close(2) is unlikely to fail after fsync.
        fd.close().await.err().map(|e| (e, path))
    }))
    .buffer_unordered(32)
    .filter_map(futures::future::ready)
    .collect()
    .await;

    if errors.is_empty() {
        Ok(())
    } else {
        Err(SyncError(errors.into_boxed_slice()))
    }
}

#[derive(Debug)]
pub struct SyncError(pub Box<[(io::Error, PathBuf)]>);

impl Display for SyncError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "failed to sync files to disk\n")?;
        for (e, path) in &self.0 {
            writeln!(f, "{e}: {path:?}")?;
        }

        Ok(())
    }
}

impl std::error::Error for SyncError {}

pub fn copy_unique_path(from: &Path, to: &Path) -> PathBuf {
    // List of compound extensions to check
    const COMPOUND_EXTENSIONS: &[&str] = &[
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz",
        ".tar.lzma",
        ".tar.sz",
        ".tar.lzo",
        ".tar.br",
        ".tar.Z",
        ".tar.pz",
    ];

    let mut to = to.to_owned();
    if let Some(file_name) = from.file_name() {
        let (stem, ext) = if from.is_dir() {
            (file_name, None)
        } else {
            COMPOUND_EXTENSIONS
                .iter()
                .copied()
                .find_map(|ext| {
                    let stem = file_name.to_str()?.strip_suffix(ext)?;
                    Some((OsStr::new(stem), Some(OsStr::new(&ext[1..]))))
                })
                .unwrap_or_else(|| (from.file_stem().unwrap_or(file_name), from.extension()))
        };

        for n in 0.. {
            if n == 0 {
                to.push(file_name);
            } else {
                let mut new_name = stem.to_os_string();
                new_name.push(format!(" ({} {n})", fl!("copy_noun")));
                if let Some(ext) = ext {
                    new_name.push(".");
                    new_name.push(ext);
                }
                to.push(new_name);
            }

            if fs::symlink_metadata(&to).is_err() {
                break;
            }
            // Continue if a copy with index exists
            to.pop();
        }
    }
    to
}

fn file_name(path: &Path) -> Cow<'_, str> {
    path.file_name()
        .map_or_else(|| fl!("unknown-folder").into(), |x| x.to_string_lossy())
}

fn parent_name(path: &Path) -> Cow<'_, str> {
    let Some(parent) = path.parent() else {
        return fl!("unknown-folder").into();
    };

    file_name(parent)
}

fn paths_parent_name(paths: &[PathBuf]) -> Cow<'_, str> {
    let Some(first_path) = paths.first() else {
        return fl!("unknown-folder").into();
    };

    let Some(parent) = first_path.parent() else {
        return fl!("unknown-folder").into();
    };

    for path in paths {
        //TODO: is it possible to have different parents, and what should be returned?
        if path.parent() != Some(parent) {
            return fl!("unknown-folder").into();
        }
    }

    file_name(parent)
}

#[derive(Clone, Debug, Default)]
pub struct OperationSelection {
    // Paths to ignore if they are already selected
    pub ignored: Vec<PathBuf>,
    // Paths to select
    pub selected: Vec<PathBuf>,
    pub(crate) moved: Vec<(PathBuf, PathBuf)>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Operation {
    /// Compress files
    Compress {
        paths: Vec<PathBuf>,
        to: PathBuf,
        archive_type: ArchiveType,
        password: Option<String>,
    },
    /// Copy items
    Copy {
        paths: Vec<PathBuf>,
        to: PathBuf,
    },
    /// Move items to the trash
    Delete {
        paths: Vec<PathBuf>,
    },
    /// Delete a path from the trash
    DeleteTrash {
        items: Vec<TrashItem>,
    },
    /// Empty the trash
    EmptyTrash,
    /// Uncompress files
    Extract {
        paths: Box<[PathBuf]>,
        to: PathBuf,
        password: Option<String>,
    },
    /// Move items
    Move {
        paths: Vec<PathBuf>,
        to: PathBuf,
        cross_device_copy: bool,
    },
    NewFile {
        path: PathBuf,
    },
    NewFolder {
        path: PathBuf,
    },
    /// Permanently delete items, skipping the trash
    PermanentlyDelete {
        paths: Box<[PathBuf]>,
    },
    RemoveFromRecents {
        paths: Box<[PathBuf]>,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    /// Restore a path from the trash
    Restore {
        items: Vec<TrashItem>,
    },
    /// Set executable and launch
    SetExecutableAndLaunch {
        path: PathBuf,
    },
    /// Set permissions
    SetPermissions {
        path: PathBuf,
        mode: u32,
    },
}

#[derive(Clone, Debug)]
pub enum OperationErrorType {
    Generic(String),
    PasswordRequired,
}
#[derive(Clone, Debug)]
pub struct OperationError {
    pub kind: OperationErrorType,
    pub(crate) trashed: Vec<PathBuf>,
    pub(crate) selection: OperationSelection,
}

impl OperationError {
    pub fn from_state(state: ControllerState, controller: &Controller) -> Self {
        let message = if state == ControllerState::Failed {
            controller.set_state(ControllerState::Failed);
            fl!("failed")
        } else {
            controller.cancel();
            fl!("cancelled")
        };

        Self {
            kind: OperationErrorType::Generic(message),
            trashed: Vec::new(),
            selection: OperationSelection::default(),
        }
    }

    pub fn from_err<T: ToString>(err: T, controller: &Controller) -> Self {
        controller.set_state(ControllerState::Failed);

        Self {
            kind: OperationErrorType::Generic(err.to_string()),
            trashed: Vec::new(),
            selection: OperationSelection::default(),
        }
    }

    pub fn from_kind(kind: OperationErrorType, controller: &Controller) -> Self {
        controller.set_state(ControllerState::Failed);
        Self {
            kind,
            trashed: Vec::new(),
            selection: OperationSelection::default(),
        }
    }

    pub fn from_msg(m: impl Into<String>) -> Self {
        Self {
            kind: OperationErrorType::Generic(m.into()),
            trashed: Vec::new(),
            selection: OperationSelection::default(),
        }
    }
    fn with_trashed(mut self, paths: Vec<PathBuf>) -> Self {
        self.trashed = paths;
        self
    }

    fn with_selection(mut self, selection: OperationSelection) -> Self {
        self.selection = selection;
        self
    }
}

impl std::error::Error for OperationError {}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            OperationErrorType::Generic(s) => s.fmt(f),
            OperationErrorType::PasswordRequired => f.write_str("Password required"),
        }
    }
}

impl Operation {
    pub fn pending_text(&self, ratio: f32, state: ControllerState) -> String {
        let percent = (ratio * 100.0) as i32;
        let progress = match state {
            ControllerState::Running | ControllerState::Completed => {
                fl!("progress", percent = percent)
            }
            ControllerState::Paused => fl!("progress-paused", percent = percent),
            ControllerState::Cancelled => fl!("progress-cancelled", percent = percent),
            ControllerState::Failed => fl!("progress-failed", percent = percent),
        };
        self.pending_text_with_progress(progress)
    }

    pub(crate) fn pending_text_with_progress(&self, progress: String) -> String {
        let progress = || progress.as_str();
        match self {
            Self::Compress { paths, to, .. } => fl!(
                "compressing",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::Copy { paths, to } => fl!(
                "copying",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::Delete { paths } => fl!(
                "moving",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = fl!("trash"),
                progress = progress()
            ),
            Self::DeleteTrash { items } => {
                fl!("deleting", items = items.len(), progress = progress())
            }
            Self::EmptyTrash => fl!("emptying-trash", progress = progress()),
            Self::Extract {
                paths,
                to,
                password: _,
            } => fl!(
                "extracting",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::Move { paths, to, .. } => fl!(
                "moving",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to),
                progress = progress()
            ),
            Self::NewFile { path } => fl!(
                "creating",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::NewFolder { path } => fl!(
                "creating",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::PermanentlyDelete { paths } => fl!("permanently-deleting", items = paths.len()),
            Self::Rename { from, to } => {
                fl!("renaming", from = file_name(from), to = file_name(to))
            }
            Self::RemoveFromRecents { paths } => fl!("removing-from-recents", items = paths.len()),
            Self::Restore { items } => fl!("restoring", items = items.len(), progress = progress()),
            Self::SetExecutableAndLaunch { path } => {
                fl!("setting-executable-and-launching", name = file_name(path))
            }
            Self::SetPermissions { path, mode } => {
                fl!(
                    "setting-permissions",
                    name = file_name(path),
                    mode = format!("{:#03o}", mode)
                )
            }
        }
    }

    pub fn failure_summary(&self) -> String {
        let source = |paths: &[PathBuf]| match paths {
            [path] => path.display().to_string(),
            _ => fl!("selected-items", items = paths.len()),
        };
        match self {
            Operation::Copy { paths, to } => fl!(
                "operation-copy-target",
                selection = source(paths),
                destination = to.display().to_string()
            ),
            Operation::Move { paths, to, .. } => fl!(
                "operation-move-target",
                selection = source(paths),
                destination = to.display().to_string()
            ),
            Operation::Delete { paths } => fl!("operation-trash-target", selection = source(paths)),
            Operation::PermanentlyDelete { paths } => {
                fl!("operation-delete-target", selection = source(paths))
            }
            Operation::Rename { from, to } => fl!(
                "renaming",
                from = from.display().to_string(),
                to = to.display().to_string()
            ),
            _ => fl!("failed-operation-title"),
        }
    }

    pub fn completed_text(&self) -> String {
        match self {
            Self::Compress { paths, to, .. } => fl!(
                "compressed",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Copy { paths, to } => fl!(
                "copied",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Delete { paths } => fl!(
                "moved",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = fl!("trash")
            ),
            Self::DeleteTrash { items } => fl!("deleted", items = items.len()),
            Self::EmptyTrash => fl!("emptied-trash"),
            Self::Extract {
                paths,
                to,
                password: _,
            } => fl!(
                "extracted",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::Move { paths, to, .. } => fl!(
                "moved",
                items = paths.len(),
                from = paths_parent_name(paths),
                to = file_name(to)
            ),
            Self::NewFile { path } => fl!(
                "created",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::NewFolder { path } => fl!(
                "created",
                name = file_name(path),
                parent = parent_name(path)
            ),
            Self::PermanentlyDelete { paths } => fl!("permanently-deleted", items = paths.len()),
            Self::RemoveFromRecents { paths } => fl!("removed-from-recents", items = paths.len()),
            Self::Rename { from, to } => fl!("renamed", from = file_name(from), to = file_name(to)),
            Self::Restore { items } => fl!("restored", items = items.len()),
            Self::SetExecutableAndLaunch { path } => {
                fl!("set-executable-and-launched", name = file_name(path))
            }
            Self::SetPermissions { path, mode } => {
                fl!(
                    "set-permissions",
                    name = file_name(path),
                    mode = format!("{:#03o}", mode)
                )
            }
        }
    }

    pub const fn show_progress_notification(&self) -> bool {
        // Long running operations show a progress notification
        match self {
            Self::Compress { .. }
            | Self::Copy { .. }
            | Self::Delete { .. }
            | Self::DeleteTrash { .. }
            | Self::EmptyTrash
            | Self::Extract { .. }
            | Self::Move { .. }
            | Self::PermanentlyDelete { .. }
            | Self::Restore { .. } => true,
            Self::NewFile { .. }
            | Self::NewFolder { .. }
            | Self::RemoveFromRecents { .. }
            | Self::Rename { .. }
            | Self::SetExecutableAndLaunch { .. }
            | Self::SetPermissions { .. } => false,
        }
    }

    pub fn toast(&self) -> Option<String> {
        match self {
            Self::Compress { .. } => Some(self.completed_text()),
            Self::Delete { .. } => Some(self.completed_text()),
            Self::Extract { .. } => Some(self.completed_text()),
            //TODO: more toasts
            _ => None,
        }
    }

    /// Perform the operation
    pub async fn perform(
        self,
        msg_tx: &Arc<TokioMutex<Sender<Message>>>,
        controller: Controller,
    ) -> Result<OperationSelection, OperationError> {
        let result = self.perform_inner(msg_tx, controller.clone()).await;
        controller.finish(result.is_ok());
        result
    }

    async fn perform_inner(
        self,
        msg_tx: &Arc<TokioMutex<Sender<Message>>>,
        controller: Controller,
    ) -> Result<OperationSelection, OperationError> {
        //TODO: IF ERROR, RETURN AN Operation THAT CAN UNDO THE CURRENT STATE
        match self {
            Self::Compress {
                paths,
                to,
                archive_type,
                password,
            } => {
                let controller_c = controller.clone();
                compio::runtime::spawn_blocking(
                    move || -> Result<OperationSelection, OperationError> {
                        let controller = controller_c;
                        let Some(relative_root) = to.parent() else {
                            return Err(OperationError::from_err(
                                format!("path {} has no parent directory", to.display()),
                                &controller,
                            ));
                        };

                        let op_sel = OperationSelection {
                            ignored: paths.clone(),
                            selected: vec![to.clone()],
                            ..OperationSelection::default()
                        };

                        let mut paths = paths;
                        for path in &paths.clone() {
                            if path.is_dir() {
                                let new_paths_it = WalkDir::new(path).into_iter();
                                for entry in new_paths_it.skip(1) {
                                    let entry = entry
                                        .map_err(|e| OperationError::from_err(e, &controller))?;
                                    paths.push(entry.into_path());
                                }
                            }
                        }

                        match archive_type {
                            ArchiveType::Tgz => {
                                let mut archive = fs::File::create(&to)
                                    .map(io::BufWriter::new)
                                    .map(|w| {
                                        flate2::write::GzEncoder::new(
                                            w,
                                            flate2::Compression::default(),
                                        )
                                    })
                                    .map(tar::Builder::new)
                                    .map_err(|e| OperationError::from_err(e, &controller))?;

                                let total_paths = paths.len();
                                for (i, path) in paths.iter().enumerate() {
                                    futures::executor::block_on(async {
                                        controller
                                            .check()
                                            .await
                                            .map_err(|e| OperationError::from_state(e, &controller))
                                    })?;

                                    controller.set_progress((i as f32) / total_paths as f32);

                                    if let Some(relative_path) = path
                                        .strip_prefix(relative_root)
                                        .map_err(|e| OperationError::from_err(e, &controller))?
                                        .to_str()
                                    {
                                        archive
                                            .append_path_with_name(path, relative_path)
                                            .map_err(|e| {
                                                OperationError::from_err(e, &controller)
                                            })?;
                                    }
                                }

                                archive
                                    .finish()
                                    .map_err(|e| OperationError::from_err(e, &controller))?;
                            }
                            ArchiveType::Zip => {
                                let mut archive = fs::File::create(&to)
                                    .map(io::BufWriter::new)
                                    .map(zip::ZipWriter::new)
                                    .map_err(|e| OperationError::from_err(e, &controller))?;

                                let total_paths = paths.len();
                                let mut buffer = vec![0; 4 * 1024 * 1024];
                                for (i, path) in paths.iter().enumerate() {
                                    futures::executor::block_on(async {
                                        controller
                                            .check()
                                            .await
                                            .map_err(|s| OperationError::from_state(s, &controller))
                                    })?;

                                    controller.set_progress((i as f32) / total_paths as f32);

                                    let mut zip_options = zip::write::SimpleFileOptions::default();
                                    if password.is_some() {
                                        zip_options = zip_options.with_aes_encryption(
                                            Aes256,
                                            password.as_deref().unwrap(),
                                        );
                                    }
                                    if let Some(relative_path) = path
                                        .strip_prefix(relative_root)
                                        .map_err(|e| OperationError::from_err(e, &controller))?
                                        .to_str()
                                    {
                                        let mut file = fs::File::open(path).map_err(|e| {
                                            OperationError::from_err(e, &controller)
                                        })?;
                                        let metadata = file.metadata().map_err(|e| {
                                            OperationError::from_err(e, &controller)
                                        })?;

                                        if let Ok(modified) = metadata.modified()
                                            && let Some(last_modified) =
                                                archive::system_time_to_zip_date_time(modified)
                                        {
                                            zip_options =
                                                zip_options.last_modified_time(last_modified);
                                        }

                                        #[cfg(unix)]
                                        {
                                            use std::os::unix::fs::MetadataExt;
                                            let mode = metadata.mode();
                                            zip_options = zip_options.unix_permissions(mode);
                                        }

                                        if path.is_file() {
                                            let total = metadata.len();
                                            if total >= 4 * 1024 * 1024 * 1024 {
                                                // The large file option must be enabled for files above 4 GiB
                                                zip_options = zip_options.large_file(true);
                                            }
                                            archive
                                                .start_file(relative_path, zip_options)
                                                .map_err(|e| {
                                                    OperationError::from_err(e, &controller)
                                                })?;
                                            let mut current = 0;
                                            loop {
                                                futures::executor::block_on(async {
                                                    controller.check().await.map_err(|s| {
                                                        OperationError::from_state(s, &controller)
                                                    })
                                                })?;

                                                let count =
                                                    file.read(&mut buffer).map_err(|e| {
                                                        OperationError::from_err(e, &controller)
                                                    })?;
                                                if count == 0 {
                                                    break;
                                                }
                                                archive.write_all(&buffer[..count]).map_err(
                                                    |e| OperationError::from_err(e, &controller),
                                                )?;
                                                current += count;

                                                let file_progress = current as f32 / total as f32;
                                                let total_progress =
                                                    (i as f32 + file_progress) / total_paths as f32;
                                                controller.set_progress(total_progress);
                                            }
                                        } else {
                                            archive
                                                .add_directory(relative_path, zip_options)
                                                .map_err(|e| {
                                                    OperationError::from_err(e, &controller)
                                                })?;
                                        }
                                    }
                                }

                                archive
                                    .finish()
                                    .map_err(|e| OperationError::from_err(e, &controller))?;
                            }
                        }

                        Ok(op_sel)
                    },
                )
                .await
                .map_err(wrap_compio_spawn_error)?
            }
            Self::Copy { paths, to } => {
                copy_or_move(paths, to, Method::Copy, msg_tx, controller).await
            }
            Self::Delete { paths } => {
                let total = paths.len();
                let mut trashed = Vec::with_capacity(total);
                for (i, path) in paths.into_iter().enumerate() {
                    if let Err(state) = controller.check().await {
                        return Err(
                            OperationError::from_state(state, &controller).with_trashed(trashed)
                        );
                    }
                    controller.set_progress((i as f32) / (total as f32));
                    let original = path.clone();
                    let result = compio::runtime::spawn_blocking(move || {
                        Trash::trash(path.clone())
                            .map_err(|error| format!("{}: {}", path.display(), error))
                    })
                    .await
                    .map_err(wrap_compio_spawn_error)
                    .and_then(|result| {
                        result.map_err(|error| OperationError::from_err(error, &controller))
                    });
                    if let Err(error) = result {
                        return Err(error.with_trashed(trashed));
                    }
                    trashed.push(original);
                }
                Ok(OperationSelection::default())
            }
            Self::DeleteTrash { items } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    let count = items.len();
                    for (i, item) in items.into_iter().enumerate() {
                        futures::executor::block_on(async {
                            controller
                                .check()
                                .await
                                .map_err(|s| OperationError::from_state(s, &controller))
                        })?;

                        controller.set_progress(i as f32 / count as f32);

                        Trash::purge(item).map_err(|e| OperationError::from_err(e, &controller))?;
                    }
                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection::default())
            }
            Self::EmptyTrash => {
                let controller_clone = controller.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    let items =
                        Trash::list().map_err(|e| OperationError::from_err(e, &controller))?;
                    let count = items.len();
                    let mut errors: Vec<String> = Vec::new();

                    for (i, item) in items.into_iter().enumerate() {
                        futures::executor::block_on(async {
                            controller
                                .check()
                                .await
                                .map_err(|s| OperationError::from_state(s, &controller))
                        })?;

                        if let Err(e) = Trash::purge(item) {
                            errors.push(e);
                        }

                        controller.set_progress(i as f32 / count as f32);
                    }

                    // Report errors at the end
                    if !errors.is_empty() {
                        log::warn!("Failed to purge {} items:", errors.len());
                        for e in &errors {
                            log::warn!("  - {e}");
                        }

                        // Return an error to signal partial failure
                        return Err(OperationError::from_err(
                            format!(
                                "Failed to delete {} of {} items. Check log for details.",
                                errors.len(),
                                count
                            ),
                            &controller,
                        ));
                    }

                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection::default())
            }
            Self::Extract {
                paths,
                to,
                password,
            } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let op_sel = compio::runtime::spawn_blocking(move || {
                        let controller = controller_clone;
                        let total_paths = paths.len();
                        let mut op_sel = OperationSelection::default();
                        for (i, path) in paths.iter().enumerate() {
                            futures::executor::block_on(async {
                                controller
                                    .check()
                                    .await
                                    .map_err(|s| OperationError::from_state(s, &controller))
                            })?;

                            controller.set_progress((i as f32) / total_paths as f32);

                            if let Some(file_name) = path.file_name().and_then(|f| f.to_str()) {
                                let dir_name = get_directory_name(file_name);
                                let mut new_dir = to.join(dir_name);

                                if new_dir.exists()
                                    && let Some(new_dir_parent) = new_dir.parent()
                                {
                                    new_dir = copy_unique_path(&new_dir, new_dir_parent);
                                }

                                op_sel.ignored.push(path.clone());
                                op_sel.selected.push(new_dir.clone());

                                crate::archive::extract(path, &new_dir, &password, &controller)?;
                            }
                        }

                        Ok::<_, OperationError>(op_sel)
                    })
                    .await
                    .map_err(wrap_compio_spawn_error)??;

                    Ok::<_, OperationError>(op_sel)
                })
                .await
                .map_err(wrap_compio_spawn_error)?
            }
            Self::Move {
                paths,
                to,
                cross_device_copy,
            } => {
                copy_or_move(
                    paths,
                    to,
                    Method::Move { cross_device_copy },
                    msg_tx,
                    controller,
                )
                .await
            }
            Self::NewFolder { path } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let controller = controller_clone;
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;
                    compio::fs::create_dir(&path)
                        .await
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                    Result::<_, OperationError>::Ok(OperationSelection {
                        ignored: Vec::new(),
                        selected: vec![path],
                        ..OperationSelection::default()
                    })
                })
            }
            .await
            .map_err(wrap_compio_spawn_error)?,
            Self::NewFile { path } => {
                let controller_clone = controller.clone();
                compio::runtime::spawn(async move {
                    let controller = controller_clone;
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;
                    compio::fs::File::create(&path)
                        .await
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                    Result::<_, OperationError>::Ok(OperationSelection {
                        ignored: Vec::new(),
                        selected: vec![path],
                        ..OperationSelection::default()
                    })
                })
            }
            .await
            .map_err(wrap_compio_spawn_error)?,
            Self::PermanentlyDelete { paths } => {
                let total = paths.len();
                for (idx, path) in paths.into_iter().enumerate() {
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;

                    controller.set_progress((idx as f32) / (total as f32));

                    tokio::task::spawn_blocking(|| {
                        if path.is_symlink() || path.is_file() {
                            fs::remove_file(path)
                        } else if path.is_dir() {
                            fs::remove_dir_all(path)
                        } else {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "File to delete is not symlink, file or directory",
                            ))
                        }
                    })
                    .await
                    .map_err(|e| OperationError::from_err(e, &controller))?
                    .map_err(|e| OperationError::from_err(e, &controller))?;
                }

                Ok(OperationSelection::default())
            }
            Self::RemoveFromRecents { paths } => {
                tokio::task::spawn_blocking(move || {
                    let path_refs = paths.iter().map(PathBuf::as_path).collect::<Box<[_]>>();
                    recently_used_xbel::remove_recently_used(&path_refs)
                })
                .await
                .map_err(|e| OperationError::from_err(e, &controller))?
                .map_err(|e| OperationError::from_err(e, &controller))?;

                Ok(OperationSelection::default())
            }
            Self::Rename { from, to } => {
                let controller_clone = controller.clone();

                compio::runtime::spawn(async move {
                    let controller = controller_clone;
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;
                    compio::fs::rename(&from, &to)
                        .await
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                    Result::<_, OperationError>::Ok(OperationSelection {
                        ignored: vec![from],
                        selected: vec![to],
                        ..OperationSelection::default()
                    })
                })
            }
            .await
            .map_err(wrap_compio_spawn_error)?,
            Self::Restore { items } => {
                let total = items.len();
                let mut paths = Vec::with_capacity(total);
                for (i, item) in items.into_iter().enumerate() {
                    controller
                        .check()
                        .await
                        .map_err(|s| OperationError::from_state(s, &controller))?;

                    controller.set_progress((i as f32) / (total as f32));

                    paths.push(item.original_path.clone());

                    compio::runtime::spawn_blocking(|| Trash::restore(item))
                        .await
                        .map_err(wrap_compio_spawn_error)?
                        .map_err(|e| OperationError::from_err(e, &controller))?;
                }
                Ok(OperationSelection {
                    ignored: Vec::new(),
                    selected: paths,
                    ..OperationSelection::default()
                })
            }
            Self::SetExecutableAndLaunch { path } => {
                controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &controller))?;

                let controller_clone = controller.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    //TODO: what to do on non-Unix systems?
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;

                        let mut perms = fs::metadata(&path)
                            .map_err(|e| OperationError::from_err(e, &controller))?
                            .permissions();
                        let current_mode = perms.mode();
                        let new_mode = current_mode | 0o111;
                        perms.set_mode(new_mode);
                        fs::set_permissions(&path, perms)
                            .map_err(|e| OperationError::from_err(e, &controller))?;
                    }

                    let mut command = std::process::Command::new(path);
                    spawn_detached(&mut command)
                        .map_err(|e| OperationError::from_err(e, &controller))?;

                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection::default())
            }
            Self::SetPermissions { path, mode } => {
                controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &controller))?;

                let controller_clone = controller.clone();
                let path_clone = path.clone();
                compio::runtime::spawn_blocking(move || -> Result<(), OperationError> {
                    let controller = controller_clone;
                    let path = path_clone;
                    //TODO: what to do on non-Unix systems?
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perms = fs::Permissions::from_mode(mode);
                        fs::set_permissions(&path, perms)
                            .map_err(|e| OperationError::from_err(e, &controller))?;
                    }

                    Ok(())
                })
                .await
                .map_err(wrap_compio_spawn_error)?
                .map_err(|e| OperationError::from_err(e, &controller))?;
                Ok(OperationSelection {
                    ignored: Vec::new(),
                    selected: vec![path],
                    ..OperationSelection::default()
                })
            }
        }
    }
}

#[track_caller]
fn wrap_compio_spawn_error(err: JoinError) -> OperationError {
    log::error!(
        "compio runtime spawn failed: {}",
        std::backtrace::Backtrace::capture()
    );

    match err {
        // Preserve error if it's already an OperationError
        JoinError::Panicked(e) => match e.downcast() {
            Ok(op_err) => *op_err,
            Err(_) => OperationError::from_msg("compio runtime spawn failed"),
        },
        JoinError::Cancelled => OperationError::from_msg("compio runtime spawn was cancelled"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};

    use cosmic::iced::futures::channel::mpsc;
    use cosmic::iced::futures::{StreamExt, future};
    use log::debug;
    use tempfile::tempdir;
    use test_log::test;
    use tokio::sync;

    use super::{Controller, Operation, OperationError, OperationSelection, ReplaceResult};
    use crate::app::test_utils::{
        NAME_LEN, NUM_DIRS, NUM_FILES, NUM_HIDDEN, NUM_NESTED, empty_fs, filter_dirs, filter_files,
        simple_fs,
    };
    use crate::app::{DialogPage, Message};
    use crate::fl;

    /// Simple wrapper around `[Operation::Copy]`
    pub async fn operation_copy(
        paths: Vec<PathBuf>,
        to: PathBuf,
    ) -> Result<OperationSelection, OperationError> {
        let id = fastrand::u64(0..u64::MAX);
        let (tx, mut rx) = mpsc::channel(1);
        let paths_clone = paths.clone();
        let to_clone = to.clone();

        // Wrap this into its own future so that it may be polled concurerntly with the message handler.
        let handle_copy = async move {
            Operation::Copy {
                paths: paths_clone,
                to: to_clone,
            }
            .perform(&sync::Mutex::new(tx).into(), Controller::default())
            .await
        };

        // Concurrently handling messages will prevent the mpsc channel from blocking when full.
        let handle_messages = async move {
            while let Some(msg) = rx.next().await {
                match msg {
                    Message::DialogPush(DialogPage::Replace { tx, .. }, _id_to_focus) => {
                        debug!("[{id}] Replace request");
                        tx.send(ReplaceResult::Cancel)
                            .await
                            .expect("Sending a response to a replace request should succeed");
                    }
                    _ => unreachable!(
                        "Only [ `Message::PendingProgress`, `Message::DialogPush(DialogPage::Replace)` ] are sent from operation"
                    ),
                }
            }
        };

        future::join(handle_messages, handle_copy).await.1
    }

    #[test(compio::test)]
    async fn copy_file_to_same_location() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, 0, 1, 0, NAME_LEN)?;
        let path = fs.path();

        // Get the first file from the first directory
        let first_dir = filter_dirs(path)?
            .next()
            .expect("Should have at least one directory");
        let first_file = filter_files(&first_dir)?
            .next()
            .expect("Should have at least one file");

        // Duplicate that file
        let base_name = first_file
            .file_name()
            .and_then(|name| name.to_str())
            .expect("File name exists and is valid");
        debug!(
            "Duplicating {} in {}",
            first_file.display(),
            first_dir.display()
        );
        operation_copy(vec![first_file.clone()], first_dir.clone())
            .await
            .expect("Copy operation should have succeeded");

        assert!(first_file.exists(), "Original file should still exist");
        let expected = first_dir.join(format!("{base_name} ({} 1)", fl!("copy_noun")));
        assert!(expected.exists(), "File should have been duplicated");

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_file_with_extension_to_same_loc() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        let base_name = "foo.txt";
        let base_path = path.join(base_name);
        File::create(&base_path)?;
        debug!("Duplicating {}", base_path.display());
        operation_copy(vec![base_path.clone()], path.to_owned())
            .await
            .expect("Copy operation should have succeeded");

        assert!(base_path.exists(), "Original file should still exist");
        let expected = path.join(format!("foo ({} 1).txt", fl!("copy_noun")));
        assert!(expected.exists(), "File should have been duplicated");

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_dir_to_same_location() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, 0, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        // First directory path
        let first_dir = filter_dirs(path)?
            .next()
            .expect("Should have at least one directory");
        let base_name = first_dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("First directory exists and has a valid name");
        debug!("Duplicating directory {}", first_dir.display());
        operation_copy(vec![first_dir.clone()], path.to_owned())
            .await
            .expect("Copy operation should have succeeded");

        assert!(first_dir.exists(), "Original directory should still exist");
        let expected = path.join(format!("{base_name} ({} 1)", fl!("copy_noun")));
        assert!(expected.exists(), "Directory should have been duplicated");

        Ok(())
    }

    #[test(compio::test)]
    async fn copying_file_multiple_times_to_same_location() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        let base_name = "cosmic";
        let base_path = path.join(base_name);
        File::create(&base_path)?;

        for i in 1..5 {
            debug!("Duplicating {}", base_path.display());
            operation_copy(vec![base_path.clone()], path.to_owned())
                .await
                .expect("Copy operation should have succeeded");
            assert!(base_path.exists(), "Original file should still exist");
            assert!(
                path.join(format!("{base_name} ({} {i})", fl!("copy_noun")))
                    .exists(),
                "File should have been duplicated (copy #{i})"
            );
        }

        Ok(())
    }

    #[cfg(unix)]
    #[test(compio::test)]
    async fn same_folder_alias_move_keeps_the_original_entry() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir()?;
        let real = fixture.path().join("real");
        let alias = fixture.path().join("alias");
        std::fs::create_dir(&real)?;
        symlink(&real, &alias)?;
        std::fs::write(real.join("file"), b"original contents")?;
        symlink(real.join("file"), real.join("link"))?;

        let (tx, mut rx) = mpsc::channel(1);
        let move_entries = Operation::Move {
            paths: vec![alias.join("file"), alias.join("link")],
            to: alias,
            cross_device_copy: false,
        };
        let execute = async move {
            move_entries
                .perform(&sync::Mutex::new(tx).into(), Controller::default())
                .await
        };
        let answer_conflicts = async move {
            while let Some(message) = rx.next().await {
                if let Message::DialogPush(DialogPage::Replace { tx, .. }, _) = message {
                    tx.send(ReplaceResult::Replace(true)).await.unwrap();
                }
            }
        };

        let (_, result) = future::join(answer_conflicts, execute).await;
        assert!(result.unwrap().moved.is_empty());
        assert_eq!(std::fs::read(real.join("file"))?, b"original contents");
        assert!(std::fs::symlink_metadata(real.join("link"))?.is_symlink());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test(compio::test)]
    async fn move_conflicts_cannot_replace_an_output_from_the_same_batch()
    -> Result<(), Box<dyn std::error::Error>> {
        for action in [
            ReplaceResult::Skip(false),
            ReplaceResult::KeepBoth,
            ReplaceResult::Replace(true),
            ReplaceResult::Cancel,
        ] {
            let fixture = tempdir()?;
            let first = fixture.path().join("first");
            let second = fixture.path().join("second");
            let existing = fixture.path().join("existing");
            let to = fixture.path().join("destination");
            for directory in [&first, &second, &existing, &to] {
                fs::create_dir(directory)?;
            }
            let first = first.join("same.txt");
            let second = second.join("same.txt");
            let existing = existing.join("old.txt");
            let first_output = to.join("same.txt");
            let old_output = to.join("old.txt");
            fs::write(&first, b"first contents")?;
            fs::write(&second, b"second contents")?;
            fs::write(&existing, b"ordinary replacement")?;
            fs::write(&old_output, b"preexisting contents")?;

            let (tx, mut rx) = mpsc::channel(1);
            let controller = Controller::default();
            let observer = controller.clone();
            let move_entries = Operation::Move {
                paths: vec![existing.clone(), first.clone(), second.clone()],
                to: to.clone(),
                cross_device_copy: false,
            };
            let execute = async move {
                move_entries
                    .perform(&sync::Mutex::new(tx).into(), controller)
                    .await
            };
            let answer_conflicts = async move {
                let mut conflicts = Vec::new();
                while let Some(message) = rx.next().await {
                    if let Message::DialogPush(
                        DialogPage::Replace {
                            can_replace, tx, ..
                        },
                        _,
                    ) = message
                    {
                        conflicts.push(can_replace);
                        let answer = if can_replace {
                            ReplaceResult::Replace(true)
                        } else {
                            action
                        };
                        tx.send(answer).await.unwrap();
                    }
                }
                conflicts
            };

            let (conflicts, selection) = future::join(answer_conflicts, execute).await;
            assert_eq!(conflicts, [true, false]);
            let selection = selection?;
            assert_eq!(observer.is_cancelled(), action == ReplaceResult::Cancel);
            assert_eq!(observer.progress() == 1.0, action != ReplaceResult::Cancel);
            observer.cancel();
            assert_eq!(observer.is_cancelled(), action == ReplaceResult::Cancel);
            assert_eq!(fs::read(&first_output)?, b"first contents");
            assert!(!first.exists());
            assert!(selection.moved.contains(&(first, first_output)));
            assert_eq!(fs::read(&old_output)?, b"ordinary replacement");
            assert_eq!(existing.exists(), action == ReplaceResult::Cancel);
            if action == ReplaceResult::KeepBoth {
                assert!(!second.exists());
                let (_, second_output) = selection
                    .moved
                    .iter()
                    .find(|(source, _)| *source == second)
                    .unwrap();
                assert_eq!(fs::read(second_output)?, b"second contents");
            } else {
                assert_eq!(fs::read(second)?, b"second contents");
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test(compio::test)]
    async fn failed_move_preserves_already_published_selection()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = tempdir()?;
        let source = fixture.path().join("source");
        let to = fixture.path().join("destination");
        fs::create_dir(&source)?;
        fs::create_dir(&to)?;
        let first = source.join("first.txt");
        let second = source.join("second.txt");
        let first_output = to.join("first.txt");
        fs::write(&first, b"first contents")?;
        fs::write(&second, b"second contents")?;
        fs::create_dir(to.join("second.txt"))?;

        let (tx, _rx) = mpsc::channel(1);
        let controller = Controller::default();
        let observer = controller.clone();
        let error = Operation::Move {
            paths: vec![first.clone(), second.clone()],
            to,
            cross_device_copy: false,
        }
        .perform(&sync::Mutex::new(tx).into(), controller)
        .await
        .unwrap_err();

        assert!(observer.is_failed());
        observer.cancel();
        assert!(observer.is_failed());
        assert_eq!(error.selection.selected, [first_output.clone()]);
        assert_eq!(
            error.selection.moved,
            [(first.clone(), first_output.clone())]
        );
        assert!(!first.exists());
        assert_eq!(fs::read(first_output)?, b"first contents");
        assert_eq!(fs::read(second)?, b"second contents");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test(compio::test)]
    #[ignore = "needs COSMIC_FILES_TEST_CASEFOLD_DIR on a disposable case-insensitive filesystem"]
    async fn move_cannot_replace_a_case_alias_of_its_own_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let disk = std::env::var_os("COSMIC_FILES_TEST_CASEFOLD_DIR")
            .expect("supply a disposable case-insensitive filesystem");
        let fixture = tempfile::tempdir_in(disk)?;
        let first = fixture.path().join("first");
        let second = fixture.path().join("second");
        let to = fixture.path().join("target");
        for directory in [&first, &second, &to] {
            fs::create_dir(directory)?;
        }
        let first = first.join("Report.txt");
        let second = second.join("report.txt");
        fs::write(&first, b"first contents")?;
        fs::write(&second, b"second contents")?;

        let (tx, mut rx) = mpsc::channel(1);
        let move_entries = Operation::Move {
            paths: vec![first.clone(), second.clone()],
            to: to.clone(),
            cross_device_copy: false,
        };
        let execute = async move {
            move_entries
                .perform(&sync::Mutex::new(tx).into(), Controller::default())
                .await
        };
        let answer_conflict = async move {
            let message = rx.next().await.expect("case alias must conflict");
            let Message::DialogPush(
                DialogPage::Replace {
                    can_replace, tx, ..
                },
                _,
            ) = message
            else {
                panic!("expected a conflict dialog");
            };
            assert!(!can_replace);
            tx.send(ReplaceResult::Replace(true)).await.unwrap();
        };

        future::join(execute, answer_conflict).await.0?;
        assert!(!first.exists());
        assert_eq!(fs::read(second)?, b"second contents");
        assert_eq!(fs::read(to.join("Report.txt"))?, b"first contents");
        assert_eq!(fs::read(to.join("report.txt"))?, b"first contents");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn keep_both_reserves_broken_symlinks_and_preserves_non_utf8_names() -> io::Result<()> {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};

        let fixture = tempdir()?;
        let name = std::ffi::OsStr::from_bytes(b"missing-\xff.txt");
        let existing = fixture.path().join(name);
        symlink("missing", &existing)?;

        let spare = super::copy_unique_path(&existing, fixture.path());
        let spare_name = spare.file_name().unwrap().as_bytes();
        assert_ne!(spare, existing);
        assert!(spare_name.starts_with(b"missing-\xff ("));
        assert!(spare_name.ends_with(b"1).txt"));
        assert_eq!(spare.parent(), Some(fixture.path()));
        assert!(fs::symlink_metadata(existing)?.is_symlink());
        Ok(())
    }

    async fn replace_during_transfer(
        operation: Operation,
        controller: Controller,
    ) -> Result<OperationSelection, OperationError> {
        let (tx, mut rx) = mpsc::channel(1);
        let execute = async move {
            operation
                .perform(&sync::Mutex::new(tx).into(), controller)
                .await
        };
        let answer_conflicts = async move {
            while let Some(message) = rx.next().await {
                if let Message::DialogPush(
                    DialogPage::Replace {
                        can_replace, tx, ..
                    },
                    _,
                ) = message
                {
                    assert!(can_replace);
                    tx.send(ReplaceResult::Replace(false)).await.unwrap();
                }
            }
        };
        future::join(answer_conflicts, execute).await.1
    }

    fn cancel_after_partial_write(
        controller: Controller,
        output_directory: PathBuf,
        name: &'static str,
        input_length: u64,
    ) -> std::thread::JoinHandle<u64> {
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(6) {
                let direct_length = fs::metadata(output_directory.join(name))
                    .ok()
                    .map(|m| m.len());
                let staged_length = fs::read_dir(&output_directory)
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .find_map(|entry| {
                        entry
                            .file_name()
                            .as_encoded_bytes()
                            .starts_with(b".cosmic-files-transfer-")
                            .then(|| fs::metadata(entry.path().join("contents")).ok())
                            .flatten()
                            .map(|metadata| metadata.len())
                    });
                let bytes = staged_length.or(direct_length).unwrap_or_default();
                if bytes >= 128 * 1024 && bytes < input_length {
                    controller.cancel();
                    return bytes;
                }
                std::thread::sleep(std::time::Duration::from_micros(250));
            }
            0
        })
    }

    #[test(compio::test)]
    async fn cancelling_an_overwrite_after_writing_begins_preserves_the_old_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        const INPUT_LENGTH: u64 = 32 * 1024 * 1024;
        let fixture = tempdir()?;
        let source_dir = fixture.path().join("source");
        let to = fixture.path().join("destination");
        fs::create_dir(&source_dir)?;
        fs::create_dir(&to)?;
        let source = source_dir.join("payload");
        let destination = to.join("payload");
        fs::File::create(&source)?.set_len(INPUT_LENGTH)?;
        fs::write(&destination, b"previous bytes")?;

        let controller = Controller::default();
        let observer = controller.clone();
        let watcher =
            cancel_after_partial_write(controller.clone(), to.clone(), "payload", INPUT_LENGTH);
        let result = replace_during_transfer(
            Operation::Copy {
                paths: vec![source.clone()],
                to: to.clone(),
            },
            controller,
        )
        .await;
        let copied_bytes = watcher.join().unwrap();
        assert!(
            copied_bytes > 0,
            "cancellation did not observe a partial write"
        );
        eprintln!("Cancelled same-device overwrite after observing {copied_bytes} staged bytes");
        assert!(result.is_err());
        assert!(observer.is_cancelled());
        assert_eq!(fs::metadata(source)?.len(), INPUT_LENGTH);
        assert_eq!(fs::read(destination)?, b"previous bytes");
        assert_eq!(fs::read_dir(to)?.count(), 1, "staging must be cleaned up");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test(compio::test)]
    #[ignore = "needs COSMIC_FILES_TEST_CROSS_DEVICE_DIR on a separate scratch filesystem"]
    async fn cancelling_cross_device_move_keeps_the_source()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::MetadataExt;

        const INPUT_LENGTH: u64 = 32 * 1024 * 1024;
        let fixture = tempdir()?;
        let destination_parent = std::env::var_os("COSMIC_FILES_TEST_CROSS_DEVICE_DIR")
            .expect("supply a separate disposable destination filesystem");
        let to = tempfile::tempdir_in(destination_parent)?;
        let source = fixture.path().join("payload");
        fs::File::create(&source)?.set_len(INPUT_LENGTH)?;
        assert_ne!(fs::metadata(&source)?.dev(), fs::metadata(to.path())?.dev());

        for cross_device_copy in [false, true] {
            let controller = Controller::default();
            let observer = controller.clone();
            let watcher = cancel_after_partial_write(
                controller.clone(),
                to.path().to_owned(),
                "payload",
                INPUT_LENGTH,
            );
            let result = replace_during_transfer(
                Operation::Move {
                    paths: vec![source.clone()],
                    to: to.path().to_owned(),
                    cross_device_copy,
                },
                controller,
            )
            .await;
            let copied_bytes = watcher.join().unwrap();
            assert!(
                copied_bytes > 0,
                "cancellation did not observe a partial write"
            );
            eprintln!(
                "Cancelled cross-device move (copy fallback {cross_device_copy}) after observing {copied_bytes} output bytes"
            );
            assert!(result.is_err());
            assert!(observer.is_cancelled());
            assert_eq!(fs::metadata(&source)?.len(), INPUT_LENGTH);
            assert_eq!(fs::read_dir(to.path())?.count(), 0);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test(compio::test)]
    #[ignore = "needs COSMIC_FILES_TEST_ENOSPC_DIR on a disposable 1 MiB filesystem"]
    async fn full_filesystem_during_replace_preserves_both_originals()
    -> Result<(), Box<dyn std::error::Error>> {
        let source_dir = tempdir()?;
        let destination_parent = std::env::var_os("COSMIC_FILES_TEST_ENOSPC_DIR")
            .expect("supply a separate disposable 1 MiB filesystem");
        let to = tempfile::tempdir_in(destination_parent)?;
        let source = source_dir.path().join("payload");
        let destination = to.path().join("payload");
        let payload = vec![0xA5; 4 * 1024 * 1024];
        fs::write(&source, &payload)?;
        fs::write(&destination, b"previous bytes")?;
        let probe = tempfile::NamedTempFile::new_in(to.path())?;
        let space_error = rustix::fs::fallocate(
            probe.as_file(),
            rustix::fs::FallocateFlags::empty(),
            0,
            payload.len() as u64,
        )
        .unwrap_err();
        assert_eq!(space_error, rustix::io::Errno::NOSPC);
        eprintln!("Scratch filesystem returned ENOSPC ({space_error})");
        probe.close()?;

        let controller = Controller::default();
        let observer = controller.clone();
        let result = replace_during_transfer(
            Operation::Copy {
                paths: vec![source.clone()],
                to: to.path().to_owned(),
            },
            controller,
        )
        .await;
        assert!(result.is_err());
        assert!(observer.is_failed());
        assert_eq!(fs::read(source)?, payload);
        assert_eq!(fs::read(destination)?, b"previous bytes");
        assert_eq!(
            fs::read_dir(to.path())?.count(),
            1,
            "staging must be cleaned up"
        );
        Ok(())
    }

    #[test(compio::test)]
    async fn copy_to_diff_dir_doesnt_dupe_files() -> io::Result<()> {
        let fs = simple_fs(NUM_FILES, NUM_HIDDEN, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
        let path = fs.path();

        let (first_dir, second_dir) = {
            let mut dirs = filter_dirs(path)?;
            (
                dirs.next().expect("Should have at least two dirs"),
                dirs.next().expect("Should have at least two dirs"),
            )
        };
        let first_file = filter_files(&first_dir)?
            .next()
            .expect("Should have at least one file");
        // Both directories have a file with the same name.
        let base_name = first_file
            .file_name()
            .and_then(|name| name.to_str())
            .expect("File name exists and is valid");

        debug!(
            "Copying {} to {}",
            first_file.display(),
            second_dir.display()
        );
        let previous_destination = std::fs::read(second_dir.join(base_name))?;
        operation_copy(vec![first_file.clone()], second_dir.clone())
            .await
            .expect("Declining the overwrite should leave the files in place");
        assert_eq!(
            std::fs::read(second_dir.join(base_name))?,
            previous_destination
        );
        assert!(
            first_dir.join(base_name).exists(),
            "First file should still exist"
        );
        assert!(
            second_dir.join(base_name).exists(),
            "Second file should still exist"
        );

        Ok(())
    }

    #[test(compio::test)]
    async fn copy_file_with_diff_name_to_diff_dir() -> io::Result<()> {
        let fs = empty_fs()?;
        let path = fs.path();

        let dir_path = path.join("cosmic");
        fs::create_dir(&dir_path)?;
        let file_path = path.join("ferris");
        File::create(&file_path)?;
        let expected = dir_path.join("ferris");

        debug!("Copying {} to {}", file_path.display(), expected.display());
        operation_copy(vec![file_path.clone()], dir_path.clone())
            .await
            .expect("Copy operation should have succeeded");

        assert!(file_path.exists(), "Original file should still exist");
        assert!(expected.exists(), "File should have been copied");

        Ok(())
    }

    #[cfg(unix)]
    #[test(compio::test)]
    async fn extract_zip_with_files_and_symlink() -> Result<(), Box<dyn std::error::Error>> {
        let fs = tempdir()?;
        let archive_path = fs.path().join("archive.zip");
        let extract_dir = fs.path().join("archive");

        {
            let file = File::create(&archive_path)?;
            let mut archive = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();

            archive.add_directory("a/", options)?;
            archive.start_file("a/FileA", options)?;
            archive.write_all(b"a")?;
            archive.start_file("FileB", options)?;
            archive.write_all(b"b")?;
            archive.add_symlink("FileC", "a/FileA", options)?;
            archive.finish()?;
        }

        let (tx, _rx) = mpsc::channel(1);
        Operation::Extract {
            paths: Box::new([archive_path]),
            to: fs.path().to_path_buf(),
            password: None,
        }
        .perform(&sync::Mutex::new(tx).into(), Controller::default())
        .await?;

        assert_eq!(fs::read_to_string(extract_dir.join("a/FileA"))?, "a");
        assert_eq!(fs::read_to_string(extract_dir.join("FileB"))?, "b");

        let link = extract_dir.join("FileC");
        assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());
        assert_eq!(fs::read_link(&link)?, Path::new("a/FileA"));
        assert_eq!(fs::read_to_string(&link)?, "a");

        Ok(())
    }
}
