#[cfg(target_os = "linux")]
use super::scan_search;
use super::{
    PathSearch, SearchMatcher, SearchOutcome, SearchProgress, SearchTraversal, WalkObservation,
    search_path, search_recent_paths, walk_search, walk_search_scoped,
};
use crate::item::SearchItem;
use crate::location::SearchLocation;
use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File, FileTimes};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

const FIXTURE_VERSION: u8 = 1;
const BUDGET_CANDIDATES: usize = 222;
const BASE_MTIME: u64 = 946_684_800;

struct SearchFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    sibling: PathBuf,
}

impl SearchFixture {
    fn new() -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("project");
        let sibling = temp.path().join("sibling");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&sibling)?;
        Ok(Self {
            _temp: temp,
            root,
            sibling,
        })
    }

    fn file(&self, name: impl AsRef<Path>, age: u64, contents: &str) -> io::Result<()> {
        write_file(&self.root.join(name), age, contents)
    }

    fn budget(&self) -> io::Result<BTreeSet<PathBuf>> {
        let mut expected = BTreeSet::from([
            PathBuf::from("budget"),
            PathBuf::from("FY2026-budget-final.ods"),
        ]);
        self.file("budget", 10, "")?;
        self.file("FY2026-budget-final.ods", 500, "")?;
        for index in 0..220 {
            let path = PathBuf::from(format!("budget-scratch-{index:03}.txt"));
            self.file(&path, 100 + index, "")?;
            expected.insert(path);
        }
        Ok(expected)
    }

    fn matches(&self, query: &str, show_hidden: bool) -> BTreeSet<PathBuf> {
        local_matches(&self.root, query, show_hidden)
    }
}

fn write_file(path: &Path, age: u64, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create(path)?;
    file.write_all(contents.as_bytes())?;
    file.set_times(
        FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(BASE_MTIME + age)),
    )
}

fn paths<const N: usize>(items: [&str; N]) -> BTreeSet<PathBuf> {
    items.into_iter().map(PathBuf::from).collect()
}

fn local_matches(root: &Path, query: &str, show_hidden: bool) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    walk_search(
        &SearchLocation::Path(root.to_path_buf()),
        query,
        show_hidden,
        || true,
        |_, hit| {
            let SearchItem::Path(path, _, _) = hit else {
                panic!("a local search returned a Trash item");
            };
            found.insert(path.strip_prefix(root).unwrap().to_path_buf());
            true
        },
    );
    found
}

#[test]
fn finds_all_222_budget_candidates_before_retention() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    let expected = fixture.budget()?;

    assert_eq!(expected.len(), BUDGET_CANDIDATES);
    assert_eq!(fixture.matches("budget", false), expected);
    let old = fixture.root.join("budget").metadata()?.modified()?;
    let newer = fixture
        .root
        .join("budget-scratch-000.txt")
        .metadata()?
        .modified()?;
    assert!(old < newer);
    Ok(())
}

#[test]
fn search_keeps_paths_and_matches_names_without_reading_contents() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("one/README.md", 1, "")?;
    fixture.file("two/README.md", 2, "")?;
    fixture.file("two/README.md.bak", 3, "")?;
    fixture.file("two/archive.tar.gz", 4, "")?;
    fixture.file("two/C++_計画.txt", 5, "")?;
    fixture.file("other.txt", 6, "only-in-file-content")?;
    fixture.file("one/report", 7, "")?;
    fixture.file("two/report.pdf", 8, "")?;

    assert_eq!(
        fixture.matches("readme", false),
        paths(["one/README.md", "two/README.md", "two/README.md.bak"])
    );
    assert_eq!(
        fixture.matches(".tar.gz", false),
        paths(["two/archive.tar.gz"])
    );
    assert_eq!(
        fixture.matches("ARCHIVE.TAR.GZ", false),
        paths(["two/archive.tar.gz"])
    );
    assert_eq!(
        fixture.matches("C++_計画", false),
        paths(["two/C++_計画.txt"])
    );
    assert_eq!(
        fixture.matches("report", false),
        paths(["one/report", "two/report.pdf"])
    );
    assert!(fixture.matches("only-in-file-content", false).is_empty());
    Ok(())
}

#[test]
fn search_respects_dot_visibility_and_descendant_boundaries() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file(".private/needle.txt", 1, "")?;
    fixture.file(".needle", 2, "")?;
    fixture.file("visible/needle.txt", 3, "")?;
    write_file(&fixture.sibling.join("needle-outside.txt"), 4, "")?;

    #[cfg(unix)]
    std::os::unix::fs::symlink(&fixture.sibling, fixture.root.join("sibling-link"))?;

    assert_eq!(
        fixture.matches("needle", false),
        paths(["visible/needle.txt"])
    );
    assert_eq!(
        fixture.matches("needle", true),
        paths([".private/needle.txt", ".needle", "visible/needle.txt"])
    );
    assert!(local_matches(&fixture.root.join("missing"), "needle", true).is_empty());
    Ok(())
}

#[test]
fn current_folder_scope_keeps_direct_hits_and_skips_descendants() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("needle.txt", 1, "")?;
    fixture.file("nested/needle.txt", 2, "")?;
    let mut hits = BTreeSet::new();
    let outcome = walk_search_scoped(
        &SearchLocation::Path(fixture.root.clone()),
        "needle",
        false,
        SearchTraversal::CurrentFolder,
        || true,
        |rank, _| {
            hits.insert(
                rank.path()
                    .strip_prefix(&fixture.root)
                    .unwrap()
                    .to_path_buf(),
            );
            true
        },
    );
    assert_eq!(outcome, SearchOutcome::Complete);
    assert_eq!(hits, paths(["needle.txt"]));
    Ok(())
}

#[test]
fn search_cancels_amid_unmatched_entries() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    for index in 0..64 {
        fixture.file(format!("unmatched-{index}.txt"), index, "")?;
    }
    let visits = Cell::new(0);
    let outcome = walk_search(
        &SearchLocation::Path(fixture.root.clone()),
        "needle",
        false,
        || {
            visits.set(visits.get() + 1);
            visits.get() < 25
        },
        |_, _| panic!("the fixture has no filename matches"),
    );
    assert_eq!(outcome, SearchOutcome::Stopped);
    assert_eq!(visits.get(), 25);
    Ok(())
}

#[test]
fn search_stops_when_a_directory_observation_cancels_the_run() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("branch/needle.txt", 1, "")?;
    let search = PathSearch {
        root: &fixture.root,
        show_hidden: true,
        traversal: SearchTraversal::Recursive,
        mount_paths: HashSet::new(),
    };
    let running = Cell::new(true);
    let outcome = search_path(
        &search,
        &SearchMatcher::new("needle"),
        &SearchProgress::default(),
        &|| running.get(),
        &mut |_, _| panic!("entries must not be emitted after cancellation"),
        Some(&mut |observation| {
            match observation {
                WalkObservation::Directory(path) if path == fixture.root => {}
                WalkObservation::Directory(_) => running.set(false),
                WalkObservation::Entry(_) => panic!("canceled subtree must not be captured"),
            }
            true
        }),
    );
    assert_eq!(outcome, SearchOutcome::Stopped);
    Ok(())
}

#[test]
fn search_reports_only_mount_boundaries_it_encounters() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("needle.txt", 1, "")?;
    fixture.file("needle mount/nested/needle.txt", 2, "")?;
    fixture.file(".needle mount/needle.txt", 3, "")?;
    let mounts = HashSet::from([
        fixture.root.join("needle mount"),
        fixture.root.join("needle mount/nested"),
        fixture.root.join(".needle mount"),
        fixture.root.join("absent"),
    ]);
    for (show_hidden, expected_excluded) in [(false, 1), (true, 2)] {
        let search = PathSearch {
            root: &fixture.root,
            show_hidden,
            traversal: SearchTraversal::Recursive,
            mount_paths: mounts.clone(),
        };
        let progress = SearchProgress::default();
        let mut hits = Vec::new();
        let outcome = search_path(
            &search,
            &SearchMatcher::new("needle"),
            &progress,
            &|| true,
            &mut |rank, _| {
                hits.push(rank.path().to_path_buf());
                true
            },
            None,
        );
        assert_eq!(outcome, SearchOutcome::Complete);
        assert_eq!(progress.excluded_mounts.get(), expected_excluded);
        assert_eq!(hits, [fixture.root.join("needle.txt")]);
    }
    Ok(())
}

#[test]
fn recents_filters_hidden_matches_before_counting_and_deduplicates_paths() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("needle-visible", 1, "")?;
    fixture.file(".needle-dot", 2, "")?;
    fixture.file("needle-by-manifest", 3, "")?;
    fixture.file(".hidden", 4, "needle-by-manifest\n")?;
    let bookmarks = [
        "needle-visible",
        ".needle-dot",
        "needle-by-manifest",
        "needle-visible",
        "needle-deleted",
    ]
    .map(|name| fixture.root.join(name));
    for (show_hidden, expected) in [
        (false, paths(["needle-visible"])),
        (
            true,
            paths(["needle-visible", ".needle-dot", "needle-by-manifest"]),
        ),
    ] {
        let mut hits = Vec::new();
        let outcome = search_recent_paths(
            bookmarks.clone(),
            &SearchMatcher::new("needle"),
            show_hidden,
            &|| true,
            &mut |rank, _| {
                hits.push(
                    rank.path()
                        .strip_prefix(&fixture.root)
                        .unwrap()
                        .to_path_buf(),
                );
                true
            },
        );
        assert_eq!(outcome, SearchOutcome::Complete);
        assert_eq!(hits.len(), expected.len());
        assert_eq!(hits.into_iter().collect::<BTreeSet<_>>(), expected);
    }
    Ok(())
}

#[test]
fn a_missing_search_root_is_unavailable() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    let outcome = walk_search(
        &SearchLocation::Path(fixture.root.join("absent")),
        "needle",
        false,
        || true,
        |_, _| panic!("no entries can come from an absent folder"),
    );
    assert_eq!(outcome, SearchOutcome::Unavailable);
    Ok(())
}

#[test]
fn a_new_search_observes_renames_and_deletions() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("source/needle-old.txt", 1, "")?;
    fixture.file("source/needle-deleted.txt", 2, "")?;

    assert_eq!(
        fixture.matches("needle", false),
        paths(["source/needle-old.txt", "source/needle-deleted.txt"])
    );

    fs::rename(
        fixture.root.join("source/needle-old.txt"),
        fixture.root.join("source/needle-renamed.txt"),
    )?;
    fs::remove_file(fixture.root.join("source/needle-deleted.txt"))?;
    assert_eq!(
        fixture.matches("needle", false),
        paths(["source/needle-renamed.txt"])
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_unreadable_subtree_does_not_discard_readable_hits() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let fixture = SearchFixture::new()?;
    fixture.file("denied/needle.txt", 1, "")?;
    fixture.file("readable/needle.txt", 2, "")?;
    let denied = fixture.root.join("denied");
    let previous = denied.metadata()?.permissions();
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o000))?;
    let inaccessible =
        fs::read_dir(&denied).is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
    let mut hits = BTreeSet::new();
    let outcome = walk_search(
        &SearchLocation::Path(fixture.root.clone()),
        "needle",
        false,
        || true,
        |rank, _| {
            hits.insert(
                rank.path()
                    .strip_prefix(&fixture.root)
                    .unwrap()
                    .to_path_buf(),
            );
            true
        },
    );
    let denied_outcome = walk_search(
        &SearchLocation::Path(denied.clone()),
        "needle",
        false,
        || true,
        |_, _| true,
    );
    fs::set_permissions(&denied, previous)?;

    // Root and filesystems without Unix mode enforcement can still read the directory.
    if inaccessible {
        assert_eq!(outcome, SearchOutcome::Partial);
        assert_eq!(denied_outcome, SearchOutcome::Inaccessible);
        assert_eq!(hits, paths(["readable/needle.txt"]));
    }
    Ok(())
}

#[test]
fn search_obeys_hidden_manifest() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file(".hidden", 1, "hidden-by-list\nwithheld\n")?;
    fixture.file("hidden-by-list", 2, "")?;
    fixture.file("withheld/needle.txt", 3, "")?;

    assert!(fixture.matches("hidden-by-list", false).is_empty());
    assert_eq!(
        fixture.matches("hidden-by-list", true),
        paths(["hidden-by-list"])
    );
    assert!(fixture.matches("needle", false).is_empty());
    assert_eq!(
        fixture.matches("needle", true),
        paths(["withheld/needle.txt"])
    );
    Ok(())
}

#[test]
fn search_finds_token_order_and_separator_variants() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("FY2026-budget-final.ods", 1, "")?;
    fixture.file("FY2026_final_budget.ods", 2, "")?;
    let expected = paths(["FY2026-budget-final.ods", "FY2026_final_budget.ods"]);

    assert_eq!(fixture.matches("budget final", false), expected);
    assert_eq!(fixture.matches("FINAL budget", false), expected);
    assert_eq!(fixture.matches("budget budget final", false), expected);
    assert!(fixture.matches("budget+final", false).is_empty());
    Ok(())
}

#[test]
fn search_finds_canonical_filename_equivalents_without_merging_paths() -> io::Result<()> {
    let fixture = SearchFixture::new()?;
    fixture.file("one/résumé.txt", 1, "")?;
    fixture.file("two/re\u{301}sume\u{301}.txt", 2, "")?;

    assert_eq!(
        fixture.matches("RÉSUMÉ", false),
        paths(["one/résumé.txt", "two/re\u{301}sume\u{301}.txt"])
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn search_preserves_non_utf8_path_identity() -> io::Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = SearchFixture::new()?;
    let raw = PathBuf::from(OsStr::from_bytes(b"byte-name-\xff"));
    fixture.file(&raw, 1, "")?;
    fixture.file("byte-name-�", 2, "")?;

    let expected = BTreeSet::from([raw.clone(), PathBuf::from("byte-name-�")]);
    assert_eq!(fixture.matches("byte-name-", false), expected);

    let items =
        super::super::path::scan_path_checked(&fixture.root, crate::config::IconSizes::default())?;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].display_name, items[1].display_name);
    for path in &expected {
        let path = fixture.root.join(path);
        assert_eq!(
            items
                .iter()
                .filter(|item| item.path_opt() == Some(&path))
                .count(),
            1
        );
    }

    fixture.file(".hidden", 3, "byte-name-�\n")?;
    let items =
        super::super::path::scan_path_checked(&fixture.root, crate::config::IconSizes::default())?;
    assert_eq!(
        items
            .iter()
            .filter(|item| !item.hidden)
            .filter_map(|item| item.path_opt())
            .collect::<Vec<_>>(),
        [&fixture.root.join(&raw)],
    );
    assert_eq!(fixture.matches("byte-name-", false), BTreeSet::from([raw]),);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "local corpus measurement; run explicitly in a release build"]
fn scanner_workload_metrics() -> io::Result<()> {
    use procfs::process::Process;
    use std::process::Command;
    use std::time::Instant;

    const RUNS: usize = 30;
    let fixture = SearchFixture::new()?;
    fixture.budget()?;
    for index in 0..1_000 {
        fixture.file(format!("depth/{}/item-{index:04}.txt", index / 25), 1, "")?;
    }
    let scope = SearchLocation::Path(fixture.root.clone());
    let wanted = fixture.root.join("budget");
    let mut first_hit = Vec::with_capacity(RUNS);
    let mut exact_hit = Vec::with_capacity(RUNS);
    let mut completion = Vec::with_capacity(RUNS);
    let mut callback_stop = Vec::with_capacity(RUNS);
    // Warm the fixture and initialize the worker before taking samples.
    assert_eq!(fixture.matches("budget", false).len(), BUDGET_CANDIDATES);
    let process = Process::myself().unwrap();
    let start_cpu = process.stat().unwrap();

    for _ in 0..RUNS {
        let start = Instant::now();
        let observations = Mutex::new((None, None, 0));
        scan_search(&scope, "budget", false, |hit| {
            let now = start.elapsed().as_micros();
            let mut observation = observations.lock().unwrap();
            observation.0.get_or_insert(now);
            if matches!(hit, SearchItem::Path(path, _, _) if path == wanted) {
                observation.1.get_or_insert(now);
            }
            observation.2 += 1;
            true
        });
        completion.push(start.elapsed().as_micros());
        let (first, exact, count) = observations.into_inner().unwrap();
        assert_eq!(count, BUDGET_CANDIDATES);
        first_hit.push(first.unwrap());
        exact_hit.push(exact.unwrap());

        let stopped_at = Mutex::new(None);
        scan_search(&scope, "budget", false, |_| {
            stopped_at.lock().unwrap().get_or_insert_with(Instant::now);
            false
        });
        callback_stop.push(
            stopped_at
                .into_inner()
                .unwrap()
                .unwrap()
                .elapsed()
                .as_micros(),
        );
    }

    fn latency(mut samples: Vec<u128>) -> (u128, u128) {
        samples.sort_unstable();
        let n = samples.len();
        (
            samples[(n * 50).div_ceil(100) - 1],
            samples[(n * 95).div_ceil(100) - 1],
        )
    }

    let end_cpu = process.stat().unwrap();
    let cpu_us = (end_cpu.utime + end_cpu.stime - start_cpu.utime - start_cpu.stime) * 1_000_000
        / procfs::ticks_per_second();
    let peak_rss = process
        .status()
        .unwrap()
        .vmhwm
        .map_or_else(|| "null".into(), |kib| kib.to_string());
    let filesystem = Command::new("stat")
        .args(["-f", "-c", "%T"])
        .arg(&fixture.root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".into(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        );
    let commit = match option_env!("COSMIC_FILES_BENCH_COMMIT") {
        Some(commit)
            if commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            commit
        }
        _ => "unknown",
    };
    let first = latency(first_hit);
    let exact = latency(exact_hit);
    let complete = latency(completion);
    let stop = latency(callback_stop);

    println!(
        concat!(
            "{{\"fixture_version\":{},\"commit\":{:?},",
            "\"boundary\":\"scanner_only\",\"cache\":\"warm\",\"samples\":{},",
            "\"arch\":{:?},\"parallelism\":{},\"filesystem\":{:?},",
            "\"features\":{{\"gvfs\":{},\"wayland\":{},\"desktop\":{},\"wgpu\":{}}},",
            "\"candidate_hits\":{},\"cpu_us_total\":{},\"process_peak_rss_kib\":{},",
            "\"first_candidate_us\":{{\"p50\":{},\"p95\":{}}},",
            "\"exact_candidate_us\":{{\"p50\":{},\"p95\":{}}},",
            "\"completion_us\":{{\"p50\":{},\"p95\":{}}},",
            "\"callback_stop_to_return_us\":{{\"p50\":{},\"p95\":{}}}}}"
        ),
        FIXTURE_VERSION,
        commit,
        RUNS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |cpus| cpus.get()),
        filesystem,
        cfg!(feature = "gvfs"),
        cfg!(feature = "wayland"),
        cfg!(feature = "desktop"),
        cfg!(feature = "wgpu"),
        BUDGET_CANDIDATES,
        cpu_us,
        peak_rss,
        first.0,
        first.1,
        exact.0,
        exact.1,
        complete.0,
        complete.1,
        stop.0,
        stop.1,
    );
    Ok(())
}
