use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use std::{fs, io};

use notify_debouncer_full::notify::{self, RecommendedWatcher};
use notify_debouncer_full::{DebouncedEvent, Debouncer, RecommendedCache};
use rustc_hash::FxHashSet;
use tokio::sync::Semaphore;

use crate::location::Location;
use crate::operation::SourceGuard;

const MAX_LOCAL_WORKERS: usize = 4;
const MAX_MOUNT_WORKERS: usize = 4;
static LOCAL_WORKERS: Semaphore = Semaphore::const_new(MAX_LOCAL_WORKERS);
static MOUNT_WORKERS: Semaphore = Semaphore::const_new(MAX_MOUNT_WORKERS);
static BACKGROUND_WORKERS: Semaphore = Semaphore::const_new(2);
static WATCHER_WORKERS: Semaphore = Semaphore::const_new(4);
static MOUNT_CACHE: tokio::sync::Mutex<Option<MountCache>> = tokio::sync::Mutex::const_new(None);
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static TARGETS: LazyLock<Mutex<HashMap<StorageTarget, Weak<Semaphore>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum StorageTarget {
    Local(Option<PathBuf>),
    MountPath(PathBuf),
    MountDevice(String),
    Network(String),
}

impl StorageTarget {
    fn new(location: &Location, mounts: &[MountPoint]) -> Self {
        if let Location::Network(uri, ..) = location {
            let endpoint = url::Url::parse(uri).ok().map(|url| {
                let host = url.host_str().unwrap_or_default();
                let port = url.port_or_known_default().unwrap_or_default();
                format!("{}:{host}:{port}", url.scheme())
            });
            return Self::Network(endpoint.unwrap_or_default());
        }
        let path = location.path_opt();
        if let Some(path) = path {
            let known = known_mount(path);
            if let Some(gvfs) = known
                .as_ref()
                .filter(|prefix| prefix.starts_with("/run/user"))
            {
                return Self::MountPath(gvfs.clone());
            }
            if let Some(mount) = mounts
                .iter()
                .find(|mount| mount.path != Path::new("/") && path.starts_with(&mount.path))
            {
                return Self::MountDevice(mount.device.clone());
            }
            if let Some(mount) = known {
                return Self::MountPath(mount);
            }
        }
        Self::Local(path.cloned())
    }

    fn permit_pool(&self) -> &'static Semaphore {
        match self {
            Self::Local(_) => &LOCAL_WORKERS,
            Self::MountPath(_) | Self::MountDevice(_) | Self::Network(_) => &MOUNT_WORKERS,
        }
    }

    fn serial_queue(self) -> Arc<Semaphore> {
        let mut targets = TARGETS.lock().unwrap_or_else(|err| err.into_inner());
        targets.retain(|_, existing| existing.strong_count() > 0);
        let target = targets.entry(self).or_default();
        if let Some(queue) = target.upgrade() {
            queue
        } else {
            let queue = Arc::new(Semaphore::new(1));
            *target = Arc::downgrade(&queue);
            queue
        }
    }
}

struct MountPoint {
    path: PathBuf,
    device: String,
    #[cfg(target_os = "linux")]
    id: u64,
    #[cfg(target_os = "linux")]
    filesystem: String,
}

/// Observation of a directory from an in-memory tab. A mount ID is only
/// meaningful within this boot and mount namespace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DirectoryIdentity {
    entry: SourceGuard,
    mount_id: Option<u64>,
}

impl DirectoryIdentity {
    pub(crate) fn from_metadata(path: &Path, metadata: &fs::Metadata) -> Option<Self> {
        if !path.is_absolute() || !metadata.is_dir() {
            return None;
        }
        #[cfg(not(unix))]
        metadata.created().ok()?;
        let path = path.components().collect::<PathBuf>();
        let mount_id = tab_mount_id(&path).ok()?;
        Some(Self {
            entry: SourceGuard::new(path, metadata),
            mount_id,
        })
    }

    pub(crate) fn revalidate(&self) -> io::Result<PathBuf> {
        let path = self.entry.path();
        if tab_mount_id(path)? != self.mount_id {
            return Err(io::ErrorKind::NotFound.into());
        }
        // Do not resolve through a new symlink to a different mount or folder.
        let mut checked = PathBuf::new();
        for component in path.components() {
            checked.push(component.as_os_str());
            let metadata = checked.symlink_metadata()?;
            if !metadata.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            if checked == path && self.entry.matches_metadata(&metadata) {
                return Ok(checked);
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }
}

#[cfg(target_os = "linux")]
fn tab_mount_id(path: &Path) -> io::Result<Option<u64>> {
    let mountinfo = fs::read("/proc/self/mountinfo")?;
    let mounts = parse_mount_points(&mountinfo);
    let mut matching = mounts.iter().filter(|mount| path.starts_with(&mount.path));
    let mount = matching.next().ok_or(io::ErrorKind::NotFound)?;
    if mount.filesystem == "autofs"
        || matching
            .next()
            .is_some_and(|other| other.path == mount.path)
    {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(Some(mount.id))
}

#[cfg(not(target_os = "linux"))]
fn tab_mount_id(_path: &Path) -> io::Result<Option<u64>> {
    Ok(None)
}

struct MountCache {
    read_at: Instant,
    points: Arc<[MountPoint]>,
}

async fn mount_points() -> Arc<[MountPoint]> {
    let mut cache = MOUNT_CACHE.lock().await;
    if let Some(cache) = cache.as_ref()
        && cache.read_at.elapsed() < Duration::from_secs(1)
    {
        return cache.points.clone();
    }

    // Procfs reports mount paths without probing any mounted filesystem.
    // Refresh off the async executor as well as the UI.
    let points = tokio::task::spawn_blocking(read_mount_points)
        .await
        .unwrap_or_default();
    *cache = Some(MountCache {
        read_at: Instant::now(),
        points: Arc::clone(&points),
    });
    points
}

fn read_mount_points() -> Arc<[MountPoint]> {
    #[cfg(target_os = "linux")]
    if let Ok(mountinfo) = std::fs::read("/proc/self/mountinfo") {
        return parse_mount_points(&mountinfo).into();
    }
    Arc::default()
}

/// Check mount ancestry from kernel tables before walking a persisted folder's
/// path. Neither procfs nor the block-device information opens that folder.
#[cfg(target_os = "linux")]
pub(crate) fn check_persistent_mounts(path: &Path) -> std::io::Result<()> {
    let mountinfo = std::fs::read("/proc/self/mountinfo")?;
    let mounts = parse_mount_points(&mountinfo);
    if persistent_mounts_allowed(path, &mounts) {
        Ok(())
    } else {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn check_persistent_mounts(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn persistent_mounts_allowed(path: &Path, mounts: &[MountPoint]) -> bool {
    mounts.iter().any(|mount| mount.path == Path::new("/"))
        && mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.path))
            .all(|mount| {
                // Unknown types include network clients, automounters and
                // user-space filesystems whose providers may run on lookup.
                matches!(
                    mount.filesystem.as_str(),
                    "overlay"
                        | "ext2"
                        | "ext3"
                        | "ext4"
                        | "btrfs"
                        | "xfs"
                        | "zfs"
                        | "f2fs"
                        | "bcachefs"
                        | "jfs"
                        | "reiserfs"
                        | "ufs"
                        | "tmpfs"
                        | "vfat"
                        | "exfat"
                        | "ntfs3"
                ) && !removable_block_device(&mount.device)
            })
}

#[cfg(target_os = "linux")]
fn removable_block_device(device: &str) -> bool {
    let Some((major, minor)) = device.split_once(':') else {
        return false;
    };
    if major.parse::<u32>().is_err() || minor.parse::<u32>().is_err() {
        return false;
    }
    let mut pending = vec![Path::new("/sys/dev/block").join(device)];
    let mut seen = FxHashSet::default();
    while let Some(entry) = pending.pop() {
        let Ok(device) = entry.canonicalize() else {
            continue;
        };
        if !seen.insert(device.clone()) {
            continue;
        }
        if device.components().any(|part| {
            part.as_os_str()
                .to_str()
                .and_then(|part| part.strip_prefix("usb"))
                .is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
                })
        }) || device.ancestors().take(2).any(|parent| {
            std::fs::read_to_string(parent.join("removable")).is_ok_and(|value| value.trim() == "1")
        }) {
            return true;
        }
        // Encrypted or joined disks can hide their backing device behind a
        // virtual block device. Follow the kernel's backing-device links.
        if let Ok(slaves) = device.join("slaves").read_dir() {
            pending.extend(slaves.flatten().map(|entry| entry.path()));
        }
    }
    false
}

/// Mounts nested beneath a chosen search root, including same-device binds.
#[cfg(target_os = "linux")]
pub(crate) fn nested_mount_paths(
    root: &Path,
    resolved: &Path,
) -> std::collections::HashSet<PathBuf> {
    read_mount_points()
        .iter()
        .filter_map(|point| {
            let relative = point.path.strip_prefix(resolved).ok()?;
            (!relative.as_os_str().is_empty()).then(|| root.join(relative))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn parse_mount_points(mountinfo: &[u8]) -> Vec<MountPoint> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let lines = mountinfo.split(|&byte| byte == b'\n');
    let mut points: Vec<_> = lines
        .filter_map(|line| {
            let mut fields = line.split(|&byte| byte == b' ');
            let id = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            let device = std::str::from_utf8(fields.nth(1)?).ok()?;
            let path_field = fields.nth(1)?;
            fields.find(|&field| field == b"-")?;
            let filesystem = std::str::from_utf8(fields.next()?).ok()?.to_owned();
            let mut remaining = path_field;
            let mut raw_path = Vec::with_capacity(path_field.len());
            while let Some((&first, rest)) = remaining.split_first() {
                if first == b'\\'
                    && let [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', tail @ ..] = rest
                {
                    raw_path.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
                    remaining = tail;
                } else {
                    raw_path.push(first);
                    remaining = rest;
                }
            }
            let path = PathBuf::from(OsString::from_vec(raw_path));
            path.is_absolute().then(|| MountPoint {
                path,
                device: device.to_owned(),
                id,
                filesystem,
            })
        })
        .collect();
    points.sort_by_key(|point| std::cmp::Reverse(point.path.components().count()));
    points
}

// The mount paths exposed by UDisks, GVFS and common manual mounts can be
// grouped before making any filesystem calls. A custom path uses its own queue.
fn known_mount(path: &Path) -> Option<PathBuf> {
    let mut components = path.components().map(|part| part.as_os_str());
    let root = components.next()?;
    if root != "/" {
        return None;
    }
    let mut prefix = PathBuf::from(root);
    let top = components.next()?;
    prefix.push(top);
    match top.to_str()? {
        "mnt" => {}
        "media" => prefix.push(components.next()?),
        "run" => {
            let kind = components.next()?;
            prefix.push(kind);
            prefix.push(components.next()?);
            match kind.to_str()? {
                "media" => {}
                "user" => {
                    let backend = components.next()?;
                    if backend != "gvfs" {
                        return None;
                    }
                    prefix.push(backend);
                }
                _ => return None,
            }
        }
        _ => return None,
    }
    prefix.push(components.next()?);
    Some(prefix)
}

#[derive(Debug)]
pub(crate) struct StorageRequest {
    id: u64,
    canceled: AtomicBool,
    notify: tokio::sync::Notify,
}

impl StorageRequest {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    pub(crate) async fn canceled(&self) {
        // notify_one stores a permit if cancellation precedes this waiter.
        if !self.canceled.load(Ordering::Acquire) {
            self.notify.notified().await;
        }
    }

    pub(crate) async fn run<T: Send + 'static>(
        self: Arc<Self>,
        location: &Location,
        phase: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        self.run_with_budget(location, phase, false, work).await
    }

    pub(crate) async fn run_background<T: Send + 'static>(
        self: Arc<Self>,
        location: &Location,
        phase: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        self.run_with_budget(location, phase, true, work).await
    }

    async fn run_with_budget<T: Send + 'static>(
        self: Arc<Self>,
        location: &Location,
        phase: &'static str,
        background: bool,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let started = Instant::now();
        let request = self.clone();
        let pending = async move {
            let mounts = mount_points().await;
            let target = StorageTarget::new(location, &mounts);
            let pool = if background {
                &BACKGROUND_WORKERS
            } else {
                target.permit_pool()
            };
            let queue = target.serial_queue();
            let (target_permit, worker_permit) = if background {
                let worker = pool.acquire().await.ok()?;
                (queue.acquire_owned().await.ok()?, worker)
            } else {
                let target = queue.acquire_owned().await.ok()?;
                (target, pool.acquire().await.ok()?)
            };
            if request.canceled.load(Ordering::Acquire) {
                return None;
            }
            log::trace!(
                "storage phase={phase} queued_us={}",
                started.elapsed().as_micros()
            );
            // A synchronous system call in progress may outlive its UI
            // request. Keep both permits until its worker actually exits.
            let result = tokio::task::spawn_blocking(move || {
                let _permits = (target_permit, worker_permit);
                let started = Instant::now();
                let result = work();
                log::trace!(
                    "storage phase={phase} worker_us={}",
                    started.elapsed().as_micros()
                );
                result
            })
            .await;
            match result {
                Ok(value) => Some(value),
                Err(err) => {
                    log::warn!("storage phase={phase} worker failed: {err}");
                    None
                }
            }
        };
        tokio::select! {
            biased;
            _ = self.canceled() => None,
            value = pending => value,
        }
    }
}

// An event that changes directory membership requires a fresh listing.
pub(crate) fn watcher_metadata_paths(
    events: &[DebouncedEvent],
    directory: &Path,
) -> Option<Vec<PathBuf>> {
    let mut metadata = Vec::new();
    for event in events {
        for path in event
            .paths
            .iter()
            .filter(|path| path.starts_with(directory))
        {
            if !matches!(
                event.kind,
                notify::EventKind::Modify(
                    notify::event::ModifyKind::Metadata(_) | notify::event::ModifyKind::Data(_)
                )
            ) {
                return None;
            }
            metadata.push(path.clone());
        }
    }
    Some(metadata)
}

pub(crate) async fn reconcile_watcher(
    watcher: Debouncer<RecommendedWatcher, RecommendedCache>,
    old_paths: FxHashSet<PathBuf>,
    new_paths: FxHashSet<PathBuf>,
) -> Option<Debouncer<RecommendedWatcher, RecommendedCache>> {
    let permit = WATCHER_WORKERS.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let started = Instant::now();
        let mut watcher = watcher;
        for path in old_paths.difference(&new_paths) {
            if let Err(err) = watcher.unwatch(path) {
                log::debug!("failed to unwatch path: {err}");
            }
        }
        for path in new_paths.difference(&old_paths) {
            if let Err(err) = watcher.watch(path, notify::RecursiveMode::NonRecursive) {
                log::debug!("failed to watch path: {err}");
            }
        }
        log::trace!(
            "storage phase=watcher worker_us={}",
            started.elapsed().as_micros()
        );
        watcher
    })
    .await
    .inspect_err(|err| log::warn!("watcher worker failed: {err}"))
    .ok()
}

#[derive(Default)]
pub(crate) struct StorageRequests(Option<Arc<StorageRequest>>);

impl StorageRequests {
    pub(crate) fn is_pending(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn start(&mut self) -> Arc<StorageRequest> {
        self.cancel();
        let request = Arc::new(StorageRequest {
            id: NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
            canceled: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        });
        self.0 = Some(request.clone());
        request
    }

    pub(crate) fn complete(&mut self, id: u64) -> bool {
        if self.0.as_ref().is_some_and(|request| request.id == id) {
            self.0.take();
            true
        } else {
            false
        }
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(request) = self.0.take() {
            request.canceled.store(true, Ordering::Release);
            request.notify.notify_one();
        }
    }
}

#[derive(Default)]
pub(crate) struct SidebarStorage {
    favorites: HashMap<PathBuf, (Option<bool>, StorageRequests)>,
}

impl SidebarStorage {
    pub(crate) fn update(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        refresh: bool,
    ) -> Vec<(PathBuf, Arc<StorageRequest>)> {
        let paths: FxHashSet<_> = paths.into_iter().collect();
        self.favorites.retain(|path, _| paths.contains(path));
        let mut requests = Vec::new();
        for path in paths {
            let (known, state) = self.favorites.entry(path.clone()).or_default();
            if !state.is_pending() && (refresh || known.is_none()) {
                requests.push((path, state.start()));
            }
        }
        requests
    }

    pub(crate) fn record(&mut self, path: &Path, id: u64, is_dir: bool) -> bool {
        let Some((known, request)) = self.favorites.get_mut(path) else {
            return false;
        };
        if !request.complete(id) {
            return false;
        }
        let changed = *known != Some(is_dir);
        *known = Some(is_dir);
        changed
    }

    pub(crate) fn is_directory(&self, path: &Path) -> bool {
        self.favorites
            .get(path)
            .and_then(|(known, _)| *known)
            .unwrap_or(true)
    }
}

impl Drop for StorageRequests {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn blocked_mount_leaves_another_mount_available_and_rejects_late_work() {
        let slow = Location::Path(PathBuf::from("/mnt/slow-device/folder"));
        let same_mount = Location::Path(PathBuf::from("/mnt/slow-device/other-folder"));
        let independent = Location::Path(PathBuf::from("/mnt/fast-device/folder"));
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, blocked) = mpsc::channel();
        let mut first = StorageRequests::default();
        let request = first.start();
        let stale_id = request.id();
        let stalled = tokio::spawn(async move {
            request
                .run(&slow, "test", move || {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                    1
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .unwrap();

        let mut queued = StorageRequests::default();
        let obsolete = queued.start();
        let old_same_mount =
            tokio::spawn(async move { obsolete.run(&same_mount, "test", || 2).await });

        let latest = first.start();
        let latest_id = latest.id();
        assert_eq!(
            tokio::time::timeout(
                Duration::from_secs(2),
                latest.run(&independent, "test", || 3),
            )
            .await
            .unwrap(),
            Some(3)
        );
        assert!(!first.complete(stale_id));
        assert!(first.complete(latest_id));
        assert_eq!(stalled.await.unwrap(), None);
        assert!(
            !old_same_mount.is_finished(),
            "a canceled UI request released a blocked worker's permit"
        );
        queued.cancel();
        assert_eq!(old_same_mount.await.unwrap(), None);
        release.send(()).unwrap();
    }

    #[test]
    fn treats_gvfs_paths_and_network_hosts_as_independent_targets() {
        let gvfs = |path| Location::Path(PathBuf::from(path));
        assert_eq!(
            StorageTarget::new(&gvfs("/run/user/1000/gvfs/smb-share:server=one/share"), &[]),
            StorageTarget::new(&gvfs("/run/user/1000/gvfs/smb-share:server=one/other"), &[])
        );
        assert_ne!(
            StorageTarget::new(&gvfs("/run/user/1000/gvfs/smb-share:server=one/share"), &[]),
            StorageTarget::new(&gvfs("/run/user/1000/gvfs/smb-share:server=two/share"), &[])
        );
        let network = |uri: &str| Location::Network(uri.to_owned(), uri.to_owned(), None);
        assert_eq!(
            StorageTarget::new(&network("smb://server/first"), &[]),
            StorageTarget::new(&network("smb://server/second"), &[])
        );
        assert_ne!(
            StorageTarget::new(&network("smb://server/first"), &[]),
            StorageTarget::new(&network("smb://another/first"), &[])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn uses_the_deepest_custom_mount_and_groups_bind_paths_by_device() {
        let mounts = parse_mount_points(
            br#"21 1 8:1 / / rw - ext4 /dev/root rw
22 21 0:41 / /mount\040space rw - fuse.fixture fixture rw
23 22 0:45 / /mount\040space/nested rw - fuse.fixture other rw
24 21 0:41 /sub /elsewhere rw - fuse.fixture fixture rw"#,
        );
        let classify = |path| StorageTarget::new(&Location::Path(PathBuf::from(path)), &mounts);
        assert_eq!(classify("/mount space/dir"), classify("/elsewhere/file"));
        assert_ne!(
            classify("/mount space/nested"),
            classify("/mount space/dir")
        );
        assert!(matches!(classify("/home/local"), StorageTarget::Local(_)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persisted_locations_reject_custom_automount_and_remote_ancestors() {
        let mounts = parse_mount_points(
            br#"21 1 0:0 / / rw - ext4 /dev/mapper/system rw
22 21 0:0 / /home rw - ext4 /dev/mapper/home rw
23 21 0:44 / /projects rw - autofs projects rw
24 23 0:0 / /projects/resolved rw - ext4 /dev/mapper/projects rw
25 21 0:47 / /lab-sync rw - nfs4 example.invalid:/sync rw"#,
        );
        assert!(persistent_mounts_allowed(
            Path::new("/home/user/project"),
            &mounts
        ));
        assert!(!persistent_mounts_allowed(
            Path::new("/projects/unresolved"),
            &mounts
        ));
        assert!(!persistent_mounts_allowed(
            Path::new("/projects/resolved/work"),
            &mounts
        ));
        assert!(!persistent_mounts_allowed(
            Path::new("/lab-sync/project"),
            &mounts
        ));
    }

    #[test]
    fn ignores_a_favorite_probe_after_removal_and_readdition() {
        let mut sidebar = SidebarStorage::default();
        let path = PathBuf::from("/mount/favorite");
        let older = sidebar.update([path.clone()], false).pop().unwrap().1;
        assert!(sidebar.update([], false).is_empty());
        let newer = sidebar.update([path.clone()], false).pop().unwrap().1;
        assert!(!sidebar.record(&path, older.id(), false));
        assert!(sidebar.is_directory(&path));
        assert!(sidebar.record(&path, newer.id(), false));
        assert!(!sidebar.is_directory(&path));
    }
}
