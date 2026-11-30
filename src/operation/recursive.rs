// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use super::guards::same_directory_entry;
use super::{Controller, OperationSelection, ReplaceResult, SourceGuard, copy_unique_path};
use crate::operation::{OperationError, SYNC_BATCH, sync_to_disk};
use anyhow::Context as AnyhowContext;
use compio::BufResult;
use compio::buf::{IntoInner, IoBuf};
use compio::driver::ToSharedFd;
use compio::driver::op::AsyncifyFd;
use compio::io::{AsyncReadAt, AsyncWriteAtExt};
use cosmic::iced::futures;
use futures::{FutureExt, StreamExt};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Instant, SystemTime};
use walkdir::WalkDir;

#[cfg(feature = "gvfs")]
use gio::prelude::FileExtManual;

#[derive(thiserror::Error, Debug)]
pub enum GioCopyError {
    #[error("controller state")]
    Controller(OperationError),
    #[cfg(feature = "gvfs")]
    #[error("gio copy failed")]
    GLib(#[from] glib::Error),
}

#[cfg(feature = "gvfs")]
fn is_gvfs_fuse_path(path: &std::path::Path) -> bool {
    dirs::runtime_dir().is_some_and(|dir| path.starts_with(dir.join("gvfs")))
}

fn different_device(source: &Path, destination: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        fs::symlink_metadata(source)
            .ok()
            .zip(
                destination
                    .parent()
                    .and_then(|parent| fs::metadata(parent).ok()),
            )
            .is_some_and(|(source, target)| source.dev() != target.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = (source, destination);
        false
    }
}

pub enum Method {
    Copy,
    Move { cross_device_copy: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OpFlow {
    Continue,
    Skip,
    Cancelled,
}

struct OpResult {
    flow: OpFlow,
    sync_file: Option<compio::fs::File>,
    destination: Option<TransferEntry>,
}

impl OpResult {
    const fn continue_with(file: Option<compio::fs::File>) -> Self {
        Self {
            flow: OpFlow::Continue,
            sync_file: file,
            destination: None,
        }
    }

    const fn skip() -> Self {
        Self {
            flow: OpFlow::Skip,
            sync_file: None,
            destination: None,
        }
    }

    const fn cancelled() -> Self {
        Self {
            flow: OpFlow::Cancelled,
            sync_file: None,
            destination: None,
        }
    }
}

pub struct Context {
    buf: Vec<u8>,
    controller: Controller,
    on_progress: Box<dyn OnProgress>,
    on_replace: Pin<Box<dyn OnReplace>>,
    pub(crate) op_sel: OperationSelection,
    replace_result_opt: Option<ReplaceResult>,
    remaining_conflicts: usize,
}

pub trait OnProgress: Fn(&Op, &Progress) + 'static {}
impl<F> OnProgress for F where F: Fn(&Op, &Progress) + 'static {}

pub trait OnReplace:
    for<'a> Fn(&'a Op, usize) -> Pin<Box<dyn Future<Output = ReplaceResult> + 'a>> + 'static
{
}
impl<F> OnReplace for F where
    F: for<'a> Fn(&'a Op, usize) -> Pin<Box<dyn Future<Output = ReplaceResult> + 'a>> + 'static
{
}

impl Context {
    pub fn new(controller: Controller) -> Self {
        Self {
            // 128K is the optimal upper size of a buffer.
            buf: vec![0u8; 128 * 1024],
            controller,
            on_progress: Box::new(|_op, _progress| {}),
            on_replace: Box::pin(|_op, _count| Box::pin(async { ReplaceResult::Cancel })),
            op_sel: OperationSelection::default(),
            replace_result_opt: None,
            remaining_conflicts: 0,
        }
    }

    pub async fn recursive_copy_or_move(
        &mut self,
        from_to_pairs: impl IntoIterator<Item = (PathBuf, PathBuf)>,
        method: Method,
    ) -> Result<OpFlow, OperationError> {
        let mut ops = Vec::new();
        let mut cleanup_ops = Vec::new();
        let mut dirty_fds = Vec::new();
        let mut dirty_dirs = HashSet::new();
        let mut root_paths = HashSet::new();
        for (from_parent, to_parent) in from_to_pairs {
            self.controller
                .check()
                .await
                .map_err(|s| OperationError::from_state(s, &self.controller))?;

            if from_parent == to_parent || same_directory_entry(&from_parent, &to_parent) {
                continue;
            }

            let copies_across_devices = matches!(
                method,
                Method::Move {
                    cross_device_copy: true
                }
            ) && different_device(&from_parent, &to_parent);

            for entry in WalkDir::new(&from_parent).follow_root_links(false) {
                self.controller
                    .check()
                    .await
                    .map_err(|s| OperationError::from_state(s, &self.controller))?;

                let entry = entry.map_err(|err| {
                    OperationError::from_err(
                        format!(
                            "failed to walk directory {}: {}",
                            from_parent.display(),
                            err
                        ),
                        &self.controller,
                    )
                })?;
                let move_entries =
                    if matches!(method, Method::Move { .. }) && !copies_across_devices {
                        let source = TransferEntry::read(entry.path())
                            .map_err(|error| OperationError::from_err(error, &self.controller))?;
                        Some(MoveEntries {
                            source,
                            destination: RefCell::new(None),
                        })
                    } else {
                        None
                    };
                let file_type = entry.file_type();
                let from = entry.into_path();
                let kind = if file_type.is_dir() {
                    OpKind::Mkdir
                } else if file_type.is_file() {
                    match method {
                        Method::Move { .. } if copies_across_devices => OpKind::Copy,
                        Method::Copy => OpKind::Copy,
                        Method::Move { cross_device_copy } => OpKind::Move { cross_device_copy },
                    }
                } else if file_type.is_symlink() {
                    let target = fs::read_link(&from).map_err(|err| {
                        OperationError::from_err(
                            format!("failed to read link {}: {}", from_parent.display(), err),
                            &self.controller,
                        )
                    })?;
                    OpKind::Symlink { target }
                } else {
                    //TODO: present dialog and allow continue
                    return Err(OperationError::from_err(
                        format!("{} is not a known file type", from.display()),
                        &self.controller,
                    ));
                };
                let to = if from == from_parent {
                    // When copying a file, from matches from_parent, and to_parent must be used
                    to_parent.clone()
                } else {
                    let relative = from.strip_prefix(&from_parent).map_err(|err| {
                        OperationError::from_err(
                            format!(
                                "failed to remove prefix {} from {}: {}",
                                from_parent.display(),
                                from.display(),
                                err
                            ),
                            &self.controller,
                        )
                    })?;
                    //TODO: ensure to is inside of to_parent?
                    to_parent.join(relative)
                };
                let op = Op {
                    kind,
                    from,
                    to,
                    skipped: Rc::new(Skip {
                        normal: Cell::new(false),
                        cleanup: Cell::new(false),
                        move_entries,
                    }),
                    is_cleanup: false,
                };
                if matches!(method, Method::Move { .. })
                    && !copies_across_devices
                    && let Some(cleanup_op) = op.move_cleanup_op()
                {
                    cleanup_ops.push(cleanup_op);
                }
                if let Some(parent) = op.to.parent() {
                    dirty_dirs.insert(parent.to_path_buf());
                }
                ops.push(op);
            }

            root_paths.insert(from_parent.clone());
            self.op_sel.ignored.push(from_parent);
        }

        // Add cleanup ops after standard ops, in reverse
        cleanup_ops.reverse();
        ops.append(&mut cleanup_ops);

        // Count potential conflicts (files that would need replacement)
        self.remaining_conflicts = ops
            .iter()
            .filter(|op| {
                matches!(
                    op.kind,
                    OpKind::Copy | OpKind::Move { .. } | OpKind::Symlink { .. }
                ) && fs::symlink_metadata(&op.to).is_ok_and(|metadata| !metadata.is_dir())
            })
            .count();

        let total_ops = ops.len();
        let mut retained_directories = HashSet::new();
        let mut root_targets = HashMap::new();
        for (current_ops, mut op) in ops.into_iter().enumerate() {
            self.controller
                .check()
                .await
                .map_err(|s| OperationError::from_state(s, &self.controller))?;

            if matches!(op.kind, OpKind::Rmdir) && retained_directories.contains(&op.from) {
                continue;
            }

            let progress = Progress {
                current_ops,
                total_ops,
                current_bytes: 0,
                total_bytes: None,
            };
            (self.on_progress)(&op, &progress);
            if op.is_cleanup && !(dirty_fds.is_empty() && dirty_dirs.is_empty()) {
                self.sync(&mut dirty_fds, &mut dirty_dirs).await?;
            }
            if matches!(method, Method::Move { .. }) && same_directory_entry(&op.from, &op.to) {
                op.skipped.normal.set(true);
                op.skipped.cleanup.set(true);
                retained_directories.extend(op.from.ancestors().skip(1).map(Path::to_path_buf));
                continue;
            }
            let result = op.run(self, progress).await.map_err(|error| {
                match error.downcast::<OperationError>() {
                    Ok(operation_error) => *operation_error,
                    Err(error) => OperationError::from_err(
                        format!(
                            "failed to {:?} {} to {}: {}",
                            op.kind,
                            op.from.display(),
                            op.to.display(),
                            error
                        ),
                        &self.controller,
                    ),
                }
            })?;
            let OpResult {
                flow, sync_file, ..
            } = result;
            if !op.is_cleanup && (flow == OpFlow::Skip || op.skipped.cleanup.get()) {
                retained_directories.extend(op.from.ancestors().skip(1).map(Path::to_path_buf));
            }

            if let Some(file) = sync_file {
                dirty_fds.push((file, op.to.clone()));
                if dirty_fds.len() >= SYNC_BATCH {
                    self.flush(std::mem::take(&mut dirty_fds)).await?;
                }
            }

            match flow {
                OpFlow::Continue if root_paths.contains(&op.from) => {
                    if op.is_cleanup {
                        if let Some(to) = root_targets.remove(&op.from) {
                            self.op_sel.moved.push((op.from, to));
                        }
                    } else {
                        self.op_sel.selected.push(op.to.clone());
                        root_targets.insert(op.from, op.to);
                    }
                }
                OpFlow::Continue | OpFlow::Skip => {}
                OpFlow::Cancelled => return Ok(OpFlow::Cancelled),
            }
        }

        self.sync(&mut dirty_fds, &mut dirty_dirs).await?;

        Ok(OpFlow::Continue)
    }

    async fn sync(
        &self,
        dirty_fds: &mut Vec<(compio::fs::File, PathBuf)>,
        dirty_dirs: &mut HashSet<PathBuf>,
    ) -> Result<(), OperationError> {
        self.flush(std::mem::take(dirty_fds)).await?;
        let dirs: Vec<_> = dirty_dirs.drain().collect();
        for chunk in dirs.chunks(SYNC_BATCH) {
            let mut fds = Vec::with_capacity(chunk.len());
            for path in chunk {
                let dir = compio::fs::OpenOptions::new()
                    .read(true)
                    .open(path)
                    .await
                    .map_err(|err| {
                        OperationError::from_err(
                            format!(
                                "failed to open parent directory to sync {}: {}",
                                path.display(),
                                err
                            ),
                            &self.controller,
                        )
                    })?;
                fds.push((dir, path.clone()));
            }
            self.flush(fds).await?;
        }
        Ok(())
    }

    async fn flush(&self, fds: Vec<(compio::fs::File, PathBuf)>) -> Result<(), OperationError> {
        sync_to_disk(fds)
            .await
            .map_err(|e| OperationError::from_err(e, &self.controller))
    }

    pub fn on_progress<F: OnProgress>(mut self, f: F) -> Self {
        self.on_progress = Box::new(f);
        self
    }

    pub fn on_replace(mut self, f: impl OnReplace + 'static) -> Self {
        self.on_replace = Box::pin(f);
        self
    }

    async fn replace(&mut self, op: &Op) -> Result<ControlFlow<OpResult, PathBuf>, Box<dyn Error>> {
        let replace_result = match self.replace_result_opt {
            Some(result) => result,
            None => (self.on_replace)(op, self.remaining_conflicts).await,
        };

        match replace_result {
            ReplaceResult::Replace(apply_to_all) => {
                if apply_to_all {
                    self.replace_result_opt = Some(replace_result);
                }
                Ok(ControlFlow::Continue(op.to.clone()))
            }
            ReplaceResult::KeepBoth => match op.to.parent() {
                Some(to_parent) => Ok(ControlFlow::Continue(copy_unique_path(&op.from, to_parent))),
                None => Err(format!("failed to get parent of {}", op.to.display()).into()),
            },
            ReplaceResult::Skip(apply_to_all) => {
                if apply_to_all {
                    self.replace_result_opt = Some(replace_result);
                }
                op.skipped.normal.set(true);
                Ok(ControlFlow::Break(OpResult::skip()))
            }
            ReplaceResult::Cancel => Ok(ControlFlow::Break(OpResult::cancelled())),
        }
    }
}

#[derive(Debug)]
pub struct Progress {
    pub current_ops: usize,
    pub total_ops: usize,
    pub current_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug)]
pub enum OpKind {
    Copy,
    Move { cross_device_copy: bool },
    Mkdir,
    Remove,
    Rmdir,
    Symlink { target: PathBuf },
}

#[derive(Debug)]
struct TransferEntry {
    identity: SourceGuard,
    version: Option<(u64, Option<SystemTime>)>,
}

impl TransferEntry {
    fn read(path: &Path) -> std::io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self {
            identity: SourceGuard::new(path.to_owned(), &metadata),
            version: metadata
                .is_file()
                .then(|| (metadata.len(), metadata.modified().ok())),
        })
    }

    fn from_open_file(path: &Path, metadata: &compio::fs::Metadata) -> Self {
        Self {
            identity: SourceGuard::from_open_file(path.to_owned(), metadata),
            version: metadata
                .is_file()
                .then(|| (metadata.len(), metadata.modified().ok())),
        }
    }

    fn verify_at(&self, path: &Path) -> std::io::Result<()> {
        let current = Self::read(path)?;
        self.verify_snapshot(&current, path)
    }

    fn verify_snapshot(&self, current: &Self, path: &Path) -> std::io::Result<()> {
        if current.identity == self.identity.at(path) && current.version == self.version {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "{}: {}",
                path.display(),
                crate::fl!("operation-source-changed")
            )))
        }
    }

    fn at(self, path: &Path) -> Self {
        Self {
            identity: self.identity.at(path),
            ..self
        }
    }
}

#[derive(Debug)]
struct MoveEntries {
    source: TransferEntry,
    destination: RefCell<Option<TransferEntry>>,
}

#[derive(Debug)]
pub struct Skip {
    /// Normal operation should be skipped
    pub normal: Cell<bool>,
    /// Cleanup operation should be skipped
    pub cleanup: Cell<bool>,
    move_entries: Option<MoveEntries>,
}

#[derive(Debug)]
pub struct Op {
    pub kind: OpKind,
    pub from: PathBuf,
    pub to: PathBuf,
    pub skipped: Rc<Skip>,
    pub is_cleanup: bool,
}

struct TransferTarget {
    output: PathBuf,
    overwrite: Option<SourceGuard>,
    _staging: Option<tempfile::TempDir>,
}

impl TransferTarget {
    async fn publish(&self, destination: &Path) -> Result<(), Box<dyn Error>> {
        if let Some(overwrite) = &self.overwrite {
            overwrite.verify().map_err(std::io::Error::other)?;
            compio::fs::rename(&self.output, destination).await?;
        }
        Ok(())
    }
}

async fn cleanup_created(path: &Path, created: Option<&SourceGuard>) {
    if created.is_some_and(|guard| guard.verify().is_ok()) {
        let _ = compio::fs::remove_file(path).await;
    }
}

impl Op {
    fn move_cleanup_op(&self) -> Option<Self> {
        let kind = match self.kind {
            OpKind::Copy | OpKind::Move { .. } | OpKind::Symlink { .. } => OpKind::Remove,
            OpKind::Mkdir => OpKind::Rmdir,
            OpKind::Remove | OpKind::Rmdir => return None,
        };
        Some(Self {
            kind,
            from: self.from.clone(),
            //TODO: it is strange to have `to` here
            to: self.to.clone(),
            skipped: self.skipped.clone(),
            is_cleanup: true,
        })
    }

    async fn run(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
    ) -> Result<OpResult, Box<dyn Error>> {
        if self.skipped.normal.get() || (self.is_cleanup && self.skipped.cleanup.get()) {
            return Ok(OpResult::skip());
        }

        let result = self.run_inner(ctx, progress).await;
        if result.is_err() {
            self.skipped.cleanup.set(true);
        }

        result
    }

    fn verify_source(&self) -> std::io::Result<()> {
        if let Some(entries) = &self.skipped.move_entries {
            entries.source.verify_at(&self.from)?;
        }
        Ok(())
    }

    fn remember_destination(&self, entry: TransferEntry) {
        if let Some(entries) = &self.skipped.move_entries {
            entries.destination.replace(Some(entry.at(&self.to)));
        }
    }

    fn verify_cleanup(&self) -> std::io::Result<()> {
        let entries = self
            .skipped
            .move_entries
            .as_ref()
            .ok_or_else(|| std::io::Error::other("move source was not verified"))?;
        entries.source.verify_at(&self.from)?;
        let destination = entries.destination.borrow();
        let destination = destination
            .as_ref()
            .ok_or_else(|| std::io::Error::other("move destination was not verified"))?;
        destination.verify_at(destination.identity.path())
    }

    async fn run_inner(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
    ) -> Result<OpResult, Box<dyn Error>> {
        match self.kind {
            OpKind::Copy => return self.run_inner_copy(ctx, progress).await,
            OpKind::Move { cross_device_copy } => {
                let target = match self.prepare_transfer(ctx).await? {
                    ControlFlow::Continue(target) => target,
                    ControlFlow::Break(flow) => return Ok(flow),
                };
                self.verify_source()?;
                match compio::fs::hard_link(&self.from, &target.output).await {
                    Ok(()) => {
                        let entry = TransferEntry::read(&target.output)?;
                        if let Some(entries) = &self.skipped.move_entries {
                            entries.source.verify_snapshot(&entry, &target.output)?;
                        }
                        target.publish(&self.to).await?;
                        entry.verify_at(&self.to)?;
                        self.remember_destination(entry);
                    }
                    Err(err) => {
                        #[cfg(windows)]
                        const EXDEV: i32 = 17;
                        #[cfg(unix)]
                        const EXDEV: i32 = libc::EXDEV as _;

                        if err.raw_os_error() == Some(EXDEV) {
                            if cross_device_copy {
                                self.skipped.cleanup.set(true);
                            }
                            return self.copy_prepared(ctx, progress, target).await;
                        }
                        return Err(err.into());
                    }
                }
            }
            OpKind::Mkdir => {
                self.verify_source()?;
                let destination = match TransferEntry::read(&self.to) {
                    Ok(entry) => entry,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        compio::fs::create_dir_all(&self.to).await?;
                        TransferEntry::read(&self.to)?
                    }
                    Err(error) => return Err(error.into()),
                };
                if !destination.identity.is_directory() {
                    return Err(std::io::Error::from(std::io::ErrorKind::NotADirectory).into());
                }
                self.remember_destination(destination);
            }
            OpKind::Remove => {
                self.verify_cleanup()?;
                compio::fs::remove_file(&self.from).await?;
            }
            OpKind::Rmdir => {
                self.verify_cleanup()?;
                compio::fs::remove_dir(&self.from).await?;
            }
            OpKind::Symlink { ref target } => {
                let link_target = target.clone();
                let target = match self.prepare_transfer(ctx).await? {
                    ControlFlow::Continue(target) => target,
                    ControlFlow::Break(flow) => return Ok(flow),
                };
                self.verify_source()?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(link_target, &target.output)?;
                #[cfg(windows)]
                if link_target.is_dir() {
                    std::os::windows::fs::symlink_dir(link_target, &target.output)?;
                } else {
                    std::os::windows::fs::symlink_file(link_target, &target.output)?;
                }
                let entry = TransferEntry::read(&target.output)?;
                target.publish(&self.to).await?;
                entry.verify_at(&self.to)?;
                self.remember_destination(entry);
            }
        }
        Ok(OpResult::continue_with(None))
    }

    async fn prepare_transfer(
        &mut self,
        ctx: &mut Context,
    ) -> Result<ControlFlow<OpResult, TransferTarget>, Box<dyn Error>> {
        let existing = match fs::symlink_metadata(&self.to) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(metadata) = existing {
            if metadata.is_dir() {
                return Err(format!("destination is a directory: {}", self.to.display()).into());
            }
            let expected = SourceGuard::new(self.to.clone(), &metadata);
            match ctx.replace(self).await? {
                ControlFlow::Continue(destination) if destination == self.to => {
                    // The old file remains in place until its replacement is complete.
                    let parent = self.to.parent().ok_or("destination has no parent")?;
                    let staging = tempfile::Builder::new()
                        .prefix(".cosmic-files-transfer-")
                        .tempdir_in(parent)?;
                    return Ok(ControlFlow::Continue(TransferTarget {
                        output: staging.path().join("contents"),
                        overwrite: Some(expected),
                        _staging: Some(staging),
                    }));
                }
                ControlFlow::Continue(destination) => self.to = destination,
                ControlFlow::Break(flow) => return Ok(ControlFlow::Break(flow)),
            }
        }
        Ok(ControlFlow::Continue(TransferTarget {
            output: self.to.clone(),
            overwrite: None,
            _staging: None,
        }))
    }

    async fn run_inner_copy(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
    ) -> Result<OpResult, Box<dyn Error>> {
        match self.prepare_transfer(ctx).await? {
            ControlFlow::Continue(target) => self.copy_prepared(ctx, progress, target).await,
            ControlFlow::Break(flow) => Ok(flow),
        }
    }

    async fn copy_prepared(
        &mut self,
        ctx: &mut Context,
        progress: Progress,
        target: TransferTarget,
    ) -> Result<OpResult, Box<dyn Error>> {
        self.verify_source()?;
        crate::operation::actively_writing_add(self.to.clone());
        let mut created = None;
        let copied = self
            .copy(
                ctx,
                progress,
                &target.output,
                target.overwrite.is_some(),
                &mut created,
            )
            .await;
        let result = async {
            let mut result = copied?;
            self.verify_source()?;
            ctx.controller
                .check()
                .await
                .map_err(|state| OperationError::from_state(state, &ctx.controller))?;
            let entry = if let Some(file) = &result.sync_file {
                let entry = TransferEntry::from_open_file(&target.output, &file.metadata().await?);
                entry.verify_at(&target.output)?;
                Some(entry)
            } else if let Some(entry) = result.destination.take() {
                entry.verify_at(&target.output)?;
                Some(entry)
            } else if self.skipped.move_entries.is_some() && !self.skipped.cleanup.get() {
                // The GIO fallback does not return an owned destination descriptor.
                return Err(
                    std::io::Error::other(crate::fl!("operation-destination-unverified")).into(),
                );
            } else {
                None
            };
            if target.overwrite.is_some() {
                if let Some(file) = result.sync_file.take() {
                    sync_to_disk(vec![(file, target.output.clone())]).await?;
                }
                target.publish(&self.to).await?;
            }
            if let Some(entry) = entry {
                entry.verify_at(&self.to)?;
                self.remember_destination(entry);
            }
            Ok(result)
        }
        .await;
        if result.is_err() {
            cleanup_created(&target.output, created.as_ref()).await;
        }
        crate::operation::actively_writing_remove(&self.to);
        result
    }

    async fn copy(
        &self,
        ctx: &mut Context,
        mut progress: Progress,
        output: &Path,
        _output_is_private: bool,
        created: &mut Option<SourceGuard>,
    ) -> Result<OpResult, Box<dyn Error>> {
        let (from_file_open_result, metadata, to_file_open_result) = cosmic::iced::futures::join!(
            async {
                compio::fs::OpenOptions::new()
                    .read(true)
                    .open(&self.from)
                    .await
                    .with_context(|| format!("failed to open {} for reading", self.from.display(),))
            },
            async { compio::fs::metadata(&self.from).await.ok() },
            // This is atomic and ensures `to` is not created by any other process
            async {
                compio::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(output)
                    .await
            }
        );

        if let Ok(file) = &to_file_open_result
            && let Ok(metadata) = file.metadata().await
        {
            *created = Some(SourceGuard::from_open_file(output.to_path_buf(), &metadata));
        }
        let from_file = from_file_open_result?;
        if let Some(entries) = &self.skipped.move_entries {
            let opened = TransferEntry::from_open_file(&self.from, &from_file.metadata().await?);
            entries.source.verify_snapshot(&opened, &self.from)?;
        }

        let mut to_file = match to_file_open_result {
            Ok(file) => file,
            #[cfg(not(feature = "gvfs"))]
            Err(why) => {
                _ = from_file.close().await;
                return Err(why)
                    .with_context(|| format!("failed to open {} for writing", self.to.display()))
                    .map_err(Into::into);
            }
            #[cfg(feature = "gvfs")]
            Err(why) => {
                _ = from_file.close().await;
                if why.kind() == std::io::ErrorKind::AlreadyExists {
                    return Err(why.into());
                }
                return self
                    .gio_copy_for_transfer(ctx, progress, output, _output_is_private)
                    .await;
            }
        };
        progress.total_bytes = metadata.as_ref().map(|m| m.len());
        (ctx.on_progress)(self, &progress);

        if let Some(metadata) = metadata.as_ref()
            && let Err(why) = to_file.set_permissions(metadata.permissions()).await
        {
            // This error is not propagated upwards as some filesystems do not support setting permissions
            if !matches!(why.kind(), std::io::ErrorKind::Unsupported) {
                tracing::warn!(?why, "failed to set permissions for {}", self.to.display(),);
            }
        }

        // Prevent spamming the progress callbacks.
        let mut last_progress_update = Instant::now();
        // io_uring/IOCP requires transferring ownership of the buffer to the kernel.
        let mut buf_in = std::mem::take(&mut ctx.buf);
        // Track where the current read/write position is at.
        let mut pos = 0;

        loop {
            let BufResult(result, buf_out) = from_file.read_at(buf_in, pos).await;

            let count = match result {
                Ok(0) => {
                    buf_in = buf_out;
                    break;
                }
                Ok(count) => count,
                Err(why) => {
                    ctx.buf = buf_out;
                    _ = futures::future::join(from_file.close(), to_file.close()).await;

                    #[cfg(feature = "gvfs")]
                    if is_gvfs_fuse_path(&self.from) {
                        tracing::warn!(
                            ?why,
                            "read failed on gvfs FUSE path {}, falling back to gio copy",
                            self.from.display()
                        );
                        cleanup_created(output, created.as_ref()).await;
                        return self
                            .gio_copy_for_transfer(ctx, progress, output, _output_is_private)
                            .await;
                    }

                    tracing::error!("failed to read: {:?}", why);
                    return Err(why).context("failed to read")?;
                }
            };

            let BufResult(result, buf_out_slice) =
                to_file.write_all_at(buf_out.slice(..count), pos).await;
            let buf_out = buf_out_slice.into_inner();

            if let Err(why) = result {
                #[cfg(feature = "gvfs")]
                if let std::io::ErrorKind::Unsupported = why.kind() {
                    ctx.buf = buf_out;
                    _ = futures::future::join(from_file.close(), to_file.close()).await;
                    // XXX: Needs updating for flushing data to disk.
                    cleanup_created(output, created.as_ref()).await;
                    return self
                        .gio_copy_for_transfer(ctx, progress, output, _output_is_private)
                        .await;
                }

                tracing::error!("failed to write: {:?}", why);
                ctx.buf = buf_out;
                _ = futures::future::join(from_file.close(), to_file.close()).await;
                return Err(why).context("failed to write")?;
            }

            progress.current_bytes += count as u64;
            pos += count as u64;

            // Avoid spamming progress messages too early.
            let current = Instant::now();
            if current.duration_since(last_progress_update).as_millis() > 49 {
                last_progress_update = current;
                (ctx.on_progress)(self, &progress);

                // Also check if the progress was cancelled.
                if let Err(state) = ctx.controller.check().await {
                    ctx.buf = buf_out;
                    tracing::warn!(
                        "operation to copy from {:?} to {:?} cancelled",
                        self.from,
                        self.to
                    );
                    _ = futures::future::join(from_file.close(), to_file.close()).await;
                    return Err(OperationError::from_state(state, &ctx.controller).into());
                }
            }

            buf_in = buf_out;
        }

        ctx.buf = buf_in;

        if let Some(metadata) = metadata.as_ref() {
            let mut times = fs::FileTimes::new();
            if let Ok(time) = metadata.modified() {
                times = times.set_modified(time);
            }
            if let Ok(time) = metadata.accessed() {
                times = times.set_accessed(time);
            }
            //TODO: upstream set_times implementation to compio?
            let op = AsyncifyFd::new(to_file.to_shared_fd(), move |file: &std::fs::File| {
                BufResult(file.set_times(times).map(|_| 0), ())
            });
            match compio::runtime::submit(op).await.0.map(|_| ()) {
                Ok(()) => {
                    tracing::info!("set times for {} to {:?}", self.to.display(), times);
                }
                Err(why) => {
                    if !matches!(why.kind(), std::io::ErrorKind::Unsupported) {
                        tracing::error!(?why, "failed to set times for {}", self.to.display());
                    }
                }
            }
        }

        Ok(OpResult::continue_with(Some(to_file)))
    }

    #[cfg(feature = "gvfs")]
    async fn gio_copy_for_transfer(
        &self,
        ctx: &mut Context,
        progress: Progress,
        output: &Path,
        output_is_private: bool,
    ) -> Result<OpResult, Box<dyn Error>> {
        let will_unlink_source = self.skipped.move_entries.is_some() && !self.skipped.cleanup.get();
        let mut result = OpResult::continue_with(None);
        if output_is_private {
            self.gio_file_copy(ctx, progress, output).await?;
            result.destination = Some(TransferEntry::read(output)?);
        } else if will_unlink_source {
            // GIO does not return an owned output descriptor. Capture the GIO
            // result in a private sibling directory before no-replace publication.
            let parent = output.parent().ok_or("destination has no parent")?;
            let staging = tempfile::Builder::new()
                .prefix(".cosmic-files-transfer-")
                .tempdir_in(parent)?;
            let staged = staging.path().join("contents");
            self.gio_file_copy(ctx, progress, &staged).await?;
            let entry = TransferEntry::read(&staged)?;
            self.verify_source()?;
            ctx.controller
                .check()
                .await
                .map_err(|state| OperationError::from_state(state, &ctx.controller))?;
            super::guards::rename_without_replacing(&staged, output).map_err(|error| {
                std::io::Error::other(format!(
                    "{}: {error}",
                    crate::fl!("operation-destination-unverified")
                ))
            })?;
            entry.verify_at(output)?;
            result.destination = Some(entry.at(output));
        } else {
            self.gio_file_copy(ctx, progress, output).await?;
        }
        Ok(result)
    }

    /// Fallback mechanism in the event that unsupported I/O error errors occur.
    /// Fixes unsupported errors when copying large files over MTP.
    /// TODO: Find what Gio.File does to work around this.
    #[cfg(feature = "gvfs")]
    async fn gio_file_copy(
        &self,
        ctx: &mut Context,
        mut progress: Progress,
        output: &Path,
    ) -> Result<(), GioCopyError> {
        let from = gio::File::for_path(&self.from);
        let to = gio::File::for_path(output);
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (pause_tx, mut pause_rx) = tokio::sync::watch::channel(false);

        let task = compio::runtime::spawn_blocking(move || {
            let glib_context = glib::MainContext::new();
            let glib_loop = glib::MainLoop::new(Some(&glib_context), false);
            glib_context.with_thread_default(move || {
                let glib_loop2 = glib_loop.clone();
                glib::MainContext::ref_thread_default().spawn_local(async move {
                    // Create a future for copying the file with `gio::File`. This also creates a progress stream.
                    let (gio_copy_fut, mut progress_stream) = from.copy_future(
                        &to,
                        gio::FileCopyFlags::ALL_METADATA,
                        glib::Priority::LOW,
                    );

                    let mut copy_fut = gio_copy_fut
                        .map(|result| result.map_err(GioCopyError::GLib))
                        .fuse();

                    let progress_fut = std::pin::pin!(async {
                        while let Some((current_bytes, _)) = progress_stream.next().await {
                            _ = progress_tx.send(current_bytes);
                        }

                        drop(progress_tx);
                        futures::future::pending::<()>().await;
                    });

                    let mut progress_fut = progress_fut.fuse();
                    let mut pause_rx2 = pause_rx.clone();

                    loop {
                        let until_paused = std::pin::pin!(pause_rx.wait_for(|paused| *paused));
                        futures::select! {
                            _ = &mut progress_fut => {},

                            result = &mut copy_fut => {
                                _ = tx.send(result.map(|_| ()));
                                glib_loop2.quit();
                                return;
                            }

                            _ = until_paused.fuse() => {
                                _ = pause_rx2.wait_for(|paused| !*paused).await;
                            }
                        }
                    }
                });

                glib_loop.run();
            })
        });

        let mut last_progress_update = Instant::now();
        let mut task = task.fuse();
        let mut rx = rx.fuse();

        loop {
            let until_paused = std::pin::pin!(ctx.controller.until_paused());
            futures::select! {
                value = progress_rx.recv().fuse() => {
                    if let Some(current_bytes) = value {
                        progress.current_bytes = current_bytes as u64;
                        let current = Instant::now();
                        if current.duration_since(last_progress_update).as_millis() > 49 {
                            last_progress_update = current;
                            (ctx.on_progress)(self, &progress);
                            // Also check if the progress was cancelled.
                            if let Err(state) = ctx.controller.check().await {
                                tracing::warn!(
                                    "operation to copy from {:?} to {:?} cancelled",
                                    self.from,
                                    self.to
                                );
                                return Err::<(), GioCopyError>(GioCopyError::Controller(
                                    OperationError::from_state(state, &ctx.controller),
                                ));
                            }
                        }
                    }
                }

                result = rx => return result.unwrap(),

                _ = task => (),

                _ = until_paused.fuse() => {
                    // Pauses an active copy while the controller state is paused.
                    _ = pause_tx.send(true);
                    ctx.controller.until_unpaused().await;
                    _ = pause_tx.send(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy_op(from: PathBuf, to: PathBuf) -> Op {
        Op {
            from,
            to,
            kind: OpKind::Copy,
            skipped: Rc::new(Skip {
                normal: Cell::new(false),
                cleanup: Cell::new(false),
                move_entries: None,
            }),
            is_cleanup: false,
        }
    }

    fn initial_progress() -> Progress {
        Progress {
            current_ops: 0,
            total_ops: 1,
            current_bytes: 0,
            total_bytes: None,
        }
    }

    #[compio::test]
    async fn failed_overwrite_keeps_the_previous_destination() -> Result<(), Box<dyn Error>> {
        let fixture = tempfile::tempdir()?;
        let missing = fixture.path().join("missing");
        let destination = fixture.path().join("destination");
        fs::write(&destination, "keep this")?;

        let mut context = Context::new(Controller::default());
        context.replace_result_opt = Some(ReplaceResult::Replace(true));
        let mut op = copy_op(missing, destination.clone());
        assert!(
            op.run_inner_copy(&mut context, initial_progress())
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&destination)?, "keep this");
        assert_eq!(fs::read_dir(fixture.path())?.count(), 1);
        Ok(())
    }

    #[compio::test]
    async fn confirmed_overwrite_publishes_complete_contents() -> Result<(), Box<dyn Error>> {
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("source");
        let destination = fixture.path().join("destination");
        fs::write(&source, "new")?;
        fs::write(&destination, "old data")?;

        let mut context = Context::new(Controller::default());
        context.replace_result_opt = Some(ReplaceResult::Replace(true));
        let mut op = copy_op(source.clone(), destination.clone());
        let result = op.run_inner_copy(&mut context, initial_progress()).await?;
        assert!(matches!(result.flow, OpFlow::Continue));
        assert_eq!(fs::read_to_string(&source)?, "new");
        assert_eq!(fs::read_to_string(&destination)?, "new");
        assert_eq!(fs::read_dir(fixture.path())?.count(), 2);
        Ok(())
    }

    #[compio::test]
    async fn skipped_child_does_not_delete_or_fail_its_source_parent() -> Result<(), Box<dyn Error>>
    {
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("source");
        let destination = fixture.path().join("destination");
        fs::create_dir_all(&source)?;
        fs::create_dir_all(&destination)?;
        fs::write(source.join("leave"), "source")?;
        fs::write(source.join("move"), "move this")?;
        fs::write(destination.join("leave"), "destination")?;

        let mut context = Context::new(Controller::default());
        context.replace_result_opt = Some(ReplaceResult::Skip(true));
        let result = context
            .recursive_copy_or_move(
                [(source.clone(), destination.clone())],
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await?;
        assert!(matches!(result, OpFlow::Continue));
        assert_eq!(fs::read_to_string(source.join("leave"))?, "source");
        assert_eq!(
            fs::read_to_string(destination.join("leave"))?,
            "destination"
        );
        assert_eq!(fs::read_to_string(destination.join("move"))?, "move this");
        assert!(!source.join("move").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[compio::test]
    async fn failed_source_unlink_keeps_the_source_after_copy() -> Result<(), Box<dyn Error>> {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir()?;
        let source_folder = fixture.path().join("read-only");
        fs::create_dir(&source_folder)?;
        let source = source_folder.join("source");
        let destination = fixture.path().join("destination");
        fs::write(&source, "preserve")?;
        let permissions = fs::metadata(&source_folder)?.permissions();
        fs::set_permissions(&source_folder, fs::Permissions::from_mode(0o500))?;
        if tempfile::NamedTempFile::new_in(&source_folder).is_ok() {
            fs::set_permissions(&source_folder, permissions)?;
            return Ok(());
        }

        let mut context = Context::new(Controller::default());
        let result = context
            .recursive_copy_or_move(
                [(source.clone(), destination.clone())],
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await;
        fs::set_permissions(&source_folder, permissions)?;
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&source)?, "preserve");
        assert_eq!(fs::read_to_string(&destination)?, "preserve");
        Ok(())
    }

    #[cfg(unix)]
    #[compio::test]
    async fn moving_a_tree_refuses_top_level_and_nested_destination_symlinks()
    -> Result<(), Box<dyn Error>> {
        use std::os::unix::fs::symlink;

        for nested in [false, true] {
            let fixture = tempfile::tempdir()?;
            let from = fixture.path().join("source");
            let to = fixture.path().join("destination");
            fs::create_dir_all(from.join("sub"))?;
            fs::write(from.join("sub/file"), b"original contents")?;
            let link = if nested {
                fs::create_dir(&to)?;
                symlink(from.join("sub"), to.join("sub"))?;
                to.join("sub")
            } else {
                symlink(&from, &to)?;
                to.clone()
            };

            let mut context = Context::new(Controller::default());
            let result = context
                .recursive_copy_or_move(
                    [(from.clone(), to)],
                    Method::Move {
                        cross_device_copy: false,
                    },
                )
                .await;
            assert!(result.is_err());
            assert_eq!(fs::read(from.join("sub/file"))?, b"original contents");
            assert!(fs::symlink_metadata(link)?.is_symlink());
        }
        Ok(())
    }

    #[compio::test]
    async fn delayed_move_cleanup_checks_both_file_entries() -> Result<(), Box<dyn Error>> {
        for replace_source in [false, true] {
            let fixture = tempfile::tempdir()?;
            let source = fixture.path().join("source");
            let destination = fixture.path().join("destination");
            let second_source = fixture.path().join("second-source");
            let second_destination = fixture.path().join("second-destination");
            fs::write(&source, b"original contents")?;
            fs::write(&second_source, b"conflicting source")?;
            fs::write(&second_destination, b"conflicting destination")?;
            let changed = if replace_source {
                source.clone()
            } else {
                destination.clone()
            };
            let replacement = fixture.path().join("replacement");
            fs::write(&replacement, b"replacement contents")?;
            let mut context = Context::new(Controller::default()).on_replace(move |_, _| {
                let changed = changed.clone();
                let replacement = replacement.clone();
                Box::pin(async move {
                    fs::rename(replacement, changed).unwrap();
                    ReplaceResult::Skip(false)
                })
            });
            let result = context
                .recursive_copy_or_move(
                    [
                        (source.clone(), destination.clone()),
                        (second_source, second_destination),
                    ],
                    Method::Move {
                        cross_device_copy: false,
                    },
                )
                .await;
            assert!(result.is_err());
            let (original, replacement) = if replace_source {
                (destination, source)
            } else {
                (source, destination)
            };
            assert_eq!(fs::read(original)?, b"original contents");
            assert_eq!(fs::read(replacement)?, b"replacement contents");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[compio::test]
    async fn direct_copy_rejects_a_replaced_output_while_its_descriptor_is_open()
    -> Result<(), Box<dyn Error>> {
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("source");
        let destination = fixture.path().join("destination");
        fs::write(&source, b"original contents")?;
        let replaced = Cell::new(false);
        let mut context = Context::new(Controller::default()).on_progress(move |op, progress| {
            if progress.total_bytes.is_some() && !replaced.replace(true) {
                fs::remove_file(&op.to).unwrap();
                fs::write(&op.to, b"replacement contents").unwrap();
            }
        });
        let mut op = copy_op(source.clone(), destination.clone());
        assert!(
            op.run_inner_copy(&mut context, initial_progress())
                .await
                .is_err()
        );
        assert_eq!(fs::read(source)?, b"original contents");
        assert_eq!(fs::read(destination)?, b"replacement contents");
        Ok(())
    }
}
