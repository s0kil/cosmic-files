use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, watch};

use super::{SearchOutcome, SearchProgress, walk_search_with_progress};
use crate::config::IconSizes;
use crate::dialog::DialogItemFilter;
use crate::item::{Item, SearchItem, item_from_search_item};
use crate::location::SearchLocation;
use crate::search_match::{RankKey, SearchOrder};
use crate::trash::TrashItemSize;

const PAGE_SIZE: usize = 200;
const PREPARE_BATCH: usize = 32;
const UPDATE_INTERVAL: Duration = Duration::from_millis(40);
const PREPARE_TIME: Duration = Duration::from_millis(12);
const DEBOUNCE: Duration = Duration::from_millis(150);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
// Blocking calls on unresponsive storage retain their permit until they finish.
static WORKERS: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum SearchTraversal {
    #[default]
    Recursive,
    CurrentFolder,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum SearchKind {
    #[default]
    Any,
    File,
    Folder,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum SearchModified {
    #[default]
    Any,
    Last24Hours,
    Last7Days,
    Last30Days,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SearchFilter {
    pub kind: SearchKind,
    pub modified: SearchModified,
}

impl SearchFilter {
    fn includes(&self, item: &SearchItem, now: SystemTime) -> bool {
        let (is_dir, modified) = match item {
            SearchItem::Path(_, _, metadata) => (metadata.is_dir(), metadata.modified().ok()),
            SearchItem::Trash(entry, size) => (
                matches!(size, TrashItemSize::Entries(_)),
                entry.time_deleted,
            ),
        };
        self.matches(is_dir, modified, now)
    }

    fn matches(&self, is_dir: bool, modified: Option<SystemTime>, now: SystemTime) -> bool {
        if (self.kind == SearchKind::File && is_dir) || (self.kind == SearchKind::Folder && !is_dir)
        {
            return false;
        }

        let days = match self.modified {
            SearchModified::Any => return true,
            SearchModified::Last24Hours => 1,
            SearchModified::Last7Days => 7,
            SearchModified::Last30Days => 30,
        };
        now.checked_sub(Duration::from_secs(days * 86_400))
            .is_some_and(|cutoff| {
                modified.is_some_and(|modified| modified >= cutoff && modified <= now)
            })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SearchSource {
    #[default]
    Direct,
    DirectIndexRebuild,
    Indexed {
        entries: usize,
        age_seconds: u64,
    },
    IndexDegraded,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SearchPhase {
    #[default]
    Idle,
    Scanning,
    Complete,
    Partial,
    Stopped,
    Inaccessible,
    Unavailable,
}

impl From<SearchOutcome> for SearchPhase {
    fn from(outcome: SearchOutcome) -> Self {
        match outcome {
            SearchOutcome::Complete => Self::Complete,
            SearchOutcome::Partial => Self::Partial,
            SearchOutcome::Stopped => Self::Stopped,
            SearchOutcome::Inaccessible => Self::Inaccessible,
            SearchOutcome::Unavailable => Self::Unavailable,
        }
    }
}

pub(crate) struct SearchRow {
    pub rank: RankKey,
    // Item owns UI state and is Send, so the worker hands it off once. The
    // consumer keeps it by identity for later snapshots of the same generation.
    pub item: Mutex<Option<Item>>,
}

pub struct SearchUpdate {
    pub(crate) generation: u64,
    pub(crate) phase: SearchPhase,
    pub(crate) source: SearchSource,
    pub(crate) rows: Vec<Arc<SearchRow>>,
    pub(crate) matched: usize,
    pub(crate) excluded_mounts: usize,
    pub(crate) has_more: bool,
    pub(crate) directory_identity: Option<crate::storage::DirectoryIdentity>,
}

impl std::fmt::Debug for SearchUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchUpdate")
            .field("generation", &self.generation)
            .field("phase", &self.phase)
            .field("source", &self.source)
            .field("matched", &self.matched)
            .field("excluded_mounts", &self.excluded_mounts)
            .field("shown", &self.rows.len())
            .field("has_more", &self.has_more)
            .finish()
    }
}

#[derive(Clone)]
pub(crate) struct SearchRun {
    pub generation: u64,
    pub location: SearchLocation,
    pub term: String,
    pub show_hidden: bool,
    pub order: SearchOrder,
    pub filter: SearchFilter,
    pub dialog_filter: Option<Arc<DialogItemFilter>>,
    pub traversal: SearchTraversal,
    pub filter_at: SystemTime,
    pub cursor: Option<RankKey>,
    pub immediate: bool,
    pub force_direct: bool,
    pub sizes: IconSizes,
    pub directory_identity: Option<crate::storage::DirectoryIdentity>,
    cancelled: Arc<AtomicBool>,
    scheduled: Instant,
}

impl Hash for SearchRun {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.generation.hash(state);
    }
}

impl SearchRun {
    pub fn new(
        location: SearchLocation,
        term: String,
        show_hidden: bool,
        sizes: IconSizes,
        order: SearchOrder,
    ) -> Self {
        let generation = NEXT_GENERATION.fetch_add(1, AtomicOrdering::Relaxed);
        Self {
            generation,
            location,
            term,
            show_hidden,
            order,
            filter: SearchFilter::default(),
            dialog_filter: None,
            traversal: SearchTraversal::default(),
            filter_at: SystemTime::now(),
            cursor: None,
            immediate: false,
            force_direct: false,
            sizes,
            directory_identity: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            scheduled: Instant::now(),
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.scheduled.elapsed()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, AtomicOrdering::Relaxed);
    }

    fn running(&self) -> bool {
        !self.cancelled.load(AtomicOrdering::Relaxed)
    }

    pub async fn start(self, updates: watch::Sender<Option<Arc<SearchUpdate>>>) {
        let generation = self.generation;
        log::trace!(
            "search schedule generation={generation} immediate={}",
            self.immediate
        );
        if !self.immediate {
            tokio::time::sleep(DEBOUNCE).await;
        }
        let Ok(permit) = WORKERS.acquire().await else {
            return;
        };
        if !self.running() || updates.is_closed() {
            return;
        }
        let worker_started = Instant::now();
        log::trace!(
            "search worker acquired generation={generation} elapsed={:?}",
            self.scheduled.elapsed()
        );
        let send_failure = updates.clone();
        if (tokio::task::spawn_blocking(move || {
            self.run(&updates);
            drop(permit);
            log::trace!(
                "search worker release generation={generation} elapsed={:?}",
                worker_started.elapsed()
            );
        })
        .await)
            .is_err()
        {
            send_failure.send_replace(Some(Arc::new(SearchUpdate {
                generation,
                phase: SearchPhase::Unavailable,
                source: SearchSource::Direct,
                rows: Vec::new(),
                matched: 0,
                excluded_mounts: 0,
                has_more: false,
                directory_identity: None,
            })));
        }
    }

    fn run(&self, updates: &watch::Sender<Option<Arc<SearchUpdate>>>) {
        let mut page = Page::new(self.order, self.cursor.as_ref());
        let mut last_update = None::<Instant>;
        let running = || self.running() && !updates.is_closed();
        let progress = SearchProgress {
            #[cfg(all(feature = "experimental-search-index", target_os = "linux"))]
            allow_index: !self.force_direct,
            track_directory_identity: true,
            expected_directory_identity: self.directory_identity.clone(),
            ..SearchProgress::default()
        };
        let outcome = walk_search_with_progress(
            &self.location,
            &self.term,
            self.show_hidden,
            self.traversal,
            &progress,
            running,
            |rank, item| {
                if !running()
                    || !self.filter.includes(&item, self.filter_at)
                    || self
                        .dialog_filter
                        .as_ref()
                        .is_some_and(|filter| !filter.includes_search(&item))
                {
                    return running();
                }
                if !running() {
                    return false;
                }
                page.push(rank, item);
                if last_update.is_none_or(|sent| sent.elapsed() >= UPDATE_INTERVAL) {
                    page.prepare_batch(self.sizes, running);
                    if running() {
                        self.publish(updates, &page, SearchPhase::Scanning, &progress);
                    }
                    last_update = Some(Instant::now());
                }
                running()
            },
        );
        // Apply the same per-batch preparation bound after enumeration.
        while running() && page.prepare_batch(self.sizes, running) {
            if running() {
                self.publish(updates, &page, SearchPhase::Scanning, &progress);
            }
        }
        let outcome = if running() {
            self.publish(updates, &page, outcome.into(), &progress);
            outcome
        } else {
            SearchOutcome::Stopped
        };
        log::trace!(
            "search finish generation={} phase={outcome:?} matched={} elapsed={:?}",
            self.generation,
            page.matched,
            self.scheduled.elapsed()
        );
    }

    fn publish(
        &self,
        updates: &watch::Sender<Option<Arc<SearchUpdate>>>,
        page: &Page<'_>,
        phase: SearchPhase,
        progress: &SearchProgress,
    ) {
        let source = progress.source.get();
        let rows: Vec<_> = page
            .rows
            .iter()
            .filter_map(|row| row.prepared.clone())
            .collect();
        log::trace!(
            "search update generation={} phase={phase:?} source={source:?} matched={} visible={} elapsed={:?}",
            self.generation,
            page.matched,
            rows.len(),
            self.scheduled.elapsed()
        );
        updates.send_replace(Some(Arc::new(SearchUpdate {
            generation: self.generation,
            phase,
            source,
            rows,
            matched: page.matched,
            excluded_mounts: progress.excluded_mounts.get(),
            has_more: page.after_cursor > PAGE_SIZE,
            directory_identity: progress.directory_identity.borrow().clone(),
        })));
    }
}

struct Candidate {
    rank: RankKey,
    raw: Option<SearchItem>,
    prepared: Option<Arc<SearchRow>>,
}

struct Page<'a> {
    order: SearchOrder,
    cursor: Option<&'a RankKey>,
    matched: usize,
    after_cursor: usize,
    rows: Vec<Candidate>,
}

impl<'a> Page<'a> {
    fn new(order: SearchOrder, cursor: Option<&'a RankKey>) -> Self {
        Self {
            order,
            cursor,
            matched: 0,
            after_cursor: 0,
            rows: Vec::with_capacity(PAGE_SIZE),
        }
    }

    fn push(&mut self, rank: RankKey, item: SearchItem) {
        self.matched += 1;
        if self
            .cursor
            .is_some_and(|cursor| rank.compare(cursor, self.order) != Ordering::Greater)
        {
            return;
        }
        self.after_cursor += 1;
        let index = self
            .rows
            .partition_point(|row| row.rank.compare(&rank, self.order) == Ordering::Less);
        if index < PAGE_SIZE {
            if self.rows.len() == PAGE_SIZE {
                self.rows.pop();
            }
            self.rows.insert(
                index,
                Candidate {
                    rank,
                    raw: Some(item),
                    prepared: None,
                },
            );
        }
    }

    fn prepare_batch(&mut self, sizes: IconSizes, running: impl Fn() -> bool) -> bool {
        let mut prepared = false;
        let started = Instant::now();
        for row in self
            .rows
            .iter_mut()
            .filter(|row| row.raw.is_some())
            .take(PREPARE_BATCH)
        {
            if !running() || (prepared && started.elapsed() >= PREPARE_TIME) {
                break;
            }
            if let Some(raw) = row.raw.take() {
                row.prepared = Some(Arc::new(SearchRow {
                    rank: row.rank.clone(),
                    item: Mutex::new(Some(item_from_search_item(raw, sizes))),
                }));
                prepared = true;
            }
        }
        prepared
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search_match::MatchQuality;
    use std::fs;
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    #[test]
    fn filters_use_kind_and_a_fixed_modification_window() {
        let now = UNIX_EPOCH + Duration::from_secs(100 * 86_400);
        let filter = SearchFilter {
            kind: SearchKind::File,
            modified: SearchModified::Last7Days,
        };
        let cutoff = now - Duration::from_secs(7 * 86_400);
        assert!(filter.matches(false, Some(cutoff), now));
        assert!(!filter.matches(false, Some(cutoff - Duration::from_secs(1)), now));
        assert!(!filter.matches(false, Some(now + Duration::from_secs(1)), now));
        assert!(!filter.matches(true, Some(cutoff), now));
        assert!(!filter.matches(false, None, now));
        assert!(SearchFilter::default().matches(true, None, now));
    }

    #[test]
    fn worker_returns_older_exact_file_and_count_before_the_result_limit() -> std::io::Result<()> {
        use std::fs::{File, FileTimes};

        let fixture = tempfile::tempdir()?;
        let old = fixture.path().join("budget");
        let stem = fixture.path().join("budget.ods");
        File::create(&old)?.set_times(FileTimes::new().set_modified(UNIX_EPOCH))?;
        File::create(&stem)?
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(2_000)))?;
        for index in 0..PAGE_SIZE + 10 {
            let path = fixture
                .path()
                .join(format!("budget-scratch-{index:03}.txt"));
            File::create(&path)?.set_times(
                FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_000)),
            )?;
        }

        let (updates, receiver) = watch::channel(None);
        let run = SearchRun::new(
            SearchLocation::Path(fixture.path().to_path_buf()),
            "budget".to_string(),
            false,
            IconSizes::default(),
            SearchOrder::Relevance,
        );
        run.run(&updates);
        let latest = receiver.borrow();
        let latest = latest.as_ref().unwrap();
        assert_eq!(latest.phase, SearchPhase::Complete);
        assert_eq!(latest.rows.len(), PAGE_SIZE);
        assert_eq!(latest.rows[0].rank.path(), old);
        assert_eq!(latest.rows[1].rank.path(), stem);
        assert_eq!(latest.matched, PAGE_SIZE + 12);
        assert!(latest.has_more);
        Ok(())
    }

    #[test]
    fn an_older_exact_match_survives_retention_and_cursor_replay_is_disjoint() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let raw = |path: &PathBuf| {
            SearchItem::Path(
                path.clone(),
                String::new(),
                fs::metadata(temp.path()).unwrap(),
            )
        };
        let populate = |page: &mut Page<'_>| {
            for index in 0..PAGE_SIZE + 22 {
                let path = PathBuf::from(format!("budget-{index:03}.txt"));
                page.push(
                    RankKey::new(
                        path.clone(),
                        MatchQuality::Prefix,
                        Some(UNIX_EPOCH + Duration::from_secs(100)),
                    ),
                    raw(&path),
                );
            }
            let path = PathBuf::from("budget");
            page.push(
                RankKey::new(path.clone(), MatchQuality::ExactName, Some(UNIX_EPOCH)),
                raw(&path),
            );
        };

        let mut first = Page::new(SearchOrder::Relevance, None);
        populate(&mut first);
        assert_eq!(first.rows[0].rank.path(), std::path::Path::new("budget"));
        assert_eq!(first.rows.len(), PAGE_SIZE);
        assert_eq!(first.matched, PAGE_SIZE + 23);

        let mut second = Page::new(
            SearchOrder::Relevance,
            Some(&first.rows.last().unwrap().rank),
        );
        populate(&mut second);
        assert_eq!(second.rows.len(), 23);
        assert_eq!(second.matched, first.matched);
        assert!(second.rows.iter().all(|row| {
            first
                .rows
                .iter()
                .all(|previous| previous.rank.path() != row.rank.path())
        }));

        let mut newest = Page::new(SearchOrder::Modified, None);
        populate(&mut newest);
        assert!(
            newest
                .rows
                .iter()
                .all(|row| row.rank.path() != std::path::Path::new("budget"))
        );
    }

    #[test]
    fn retention_and_cursor_follow_the_selected_order_without_arrival_order_gaps() {
        let fixture = tempfile::NamedTempFile::new().unwrap();
        let metadata = fixture.path().metadata().unwrap();
        let mut ranks: Vec<_> = (0..PAGE_SIZE + 5)
            .map(|index| {
                RankKey::new(
                    PathBuf::from(format!("budget-{index:03}.ods")),
                    MatchQuality::Prefix,
                    Some(UNIX_EPOCH),
                )
            })
            .collect();
        let name_winner = PathBuf::from("a-budget.txt");
        let modified_winner = PathBuf::from("z-budget.txt");
        ranks.push(RankKey::new(
            name_winner.clone(),
            MatchQuality::AllTokens,
            Some(UNIX_EPOCH),
        ));
        ranks.push(RankKey::new(
            modified_winner.clone(),
            MatchQuality::AllTokens,
            Some(UNIX_EPOCH + Duration::from_secs(1)),
        ));
        let retain = |page: &mut Page<'_>, rank: &RankKey| {
            page.push(
                rank.clone(),
                SearchItem::Path(rank.path().to_path_buf(), String::new(), metadata.clone()),
            );
        };

        for (order, winner) in [
            (SearchOrder::Relevance, PathBuf::from("budget-000.ods")),
            (SearchOrder::Name, name_winner.clone()),
            (SearchOrder::Modified, modified_winner.clone()),
        ] {
            let mut page = Page::new(order, None);
            for rank in &ranks {
                retain(&mut page, rank);
            }
            assert_eq!(page.rows[0].rank.path(), winner);
            assert_eq!(page.rows.len(), PAGE_SIZE);
            if order == SearchOrder::Relevance {
                assert!(page.rows.iter().all(|row| {
                    ![&name_winner, &modified_winner]
                        .iter()
                        .any(|winner| row.rank.path() == **winner)
                }));
            }

            let mut reversed = Page::new(order, None);
            let mut continuation = Page::new(order, Some(&page.rows.last().unwrap().rank));
            for rank in ranks.iter().rev() {
                retain(&mut reversed, rank);
                retain(&mut continuation, rank);
            }
            assert!(
                page.rows
                    .iter()
                    .zip(&reversed.rows)
                    .all(|(a, b)| a.rank.path() == b.rank.path())
            );
            let mut expected = ranks.iter().collect::<Vec<_>>();
            expected.sort_by(|a, b| a.compare(b, order));
            let actual = page
                .rows
                .iter()
                .chain(&continuation.rows)
                .map(|row| row.rank.path())
                .collect::<Vec<_>>();
            assert_eq!(
                actual,
                expected.iter().map(|row| row.path()).collect::<Vec<_>>()
            );
        }
    }
}
