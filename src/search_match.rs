// SPDX-License-Identifier: GPL-3.0-only

use crate::localize::LANGUAGE_SORTER;
use icu::{casemap::CaseMapper, normalizer::ComposingNormalizer};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Earlier variants are stronger filename matches.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum MatchQuality {
    ExactName,
    ExactStem,
    Prefix,
    AllTokens,
    Substring,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum SearchOrder {
    #[default]
    Relevance,
    Name,
    Modified,
}

pub(crate) struct SearchMatcher {
    query: String,
    tokens: Vec<String>,
}

impl SearchMatcher {
    pub(crate) fn new(query: &str) -> Self {
        let query = if query.trim().is_empty() {
            String::new()
        } else {
            comparison_key(query).into_owned()
        };
        let tokens = words(&query).map(str::to_owned).collect();
        Self { query, tokens }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.query.is_empty()
    }

    pub(crate) fn match_name(&self, name: &OsStr) -> Option<MatchQuality> {
        if self.is_empty() {
            return None;
        }

        // The comparison string is never used as a filesystem identity.
        let display_name = name.to_string_lossy();
        let name = comparison_key(&display_name);
        let query = self.query.as_str();
        let stem = Path::new(name.as_ref())
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or(name.as_ref());

        if name == query {
            Some(MatchQuality::ExactName)
        } else if stem == query {
            Some(MatchQuality::ExactStem)
        } else if name.starts_with(query) {
            Some(MatchQuality::Prefix)
        } else if !self.tokens.is_empty()
            && self
                .tokens
                .iter()
                .all(|needle| words(&name).chain(words(stem)).any(|word| word == needle))
        {
            Some(MatchQuality::AllTokens)
        } else if name.contains(query) {
            Some(MatchQuality::Substring)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RankKey {
    path: PathBuf,
    name: String,
    quality: MatchQuality,
    modified: Option<SystemTime>,
}

impl RankKey {
    pub(crate) fn new(path: PathBuf, quality: MatchQuality, modified: Option<SystemTime>) -> Self {
        let display_name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let name = comparison_key(&display_name).into_owned();
        Self {
            path,
            name,
            quality,
            modified,
        }
    }

    /// Rank an item whose visible filename differs from its path identity.
    pub(crate) fn with_name(
        path: PathBuf,
        name: &OsStr,
        quality: MatchQuality,
        modified: Option<SystemTime>,
    ) -> Self {
        let name = comparison_key(&name.to_string_lossy()).into_owned();
        Self {
            path,
            name,
            quality,
            modified,
        }
    }

    pub(crate) fn quality(&self) -> MatchQuality {
        self.quality
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Compare using the selected order, with the best result first.
    pub(crate) fn compare(&self, other: &Self, order: SearchOrder) -> Ordering {
        let primary = match order {
            SearchOrder::Relevance => self.quality.cmp(&other.quality),
            SearchOrder::Name => Ordering::Equal,
            SearchOrder::Modified => other.modified.cmp(&self.modified),
        };
        primary
            .then_with(|| LANGUAGE_SORTER.compare(&self.name, &other.name))
            .then_with(|| self.path().as_os_str().cmp(other.path().as_os_str()))
    }
}

fn words(name: &str) -> impl Iterator<Item = &str> {
    name.split(|ch: char| ch.is_whitespace() || matches!(ch, '-' | '_'))
        .filter(|word| !word.is_empty())
}

fn comparison_key(name: &str) -> Cow<'_, str> {
    if name.is_ascii() {
        return if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(name)
        };
    }

    let normalizer = ComposingNormalizer::new_nfc();
    let normalized = normalizer.normalize(name);
    let folded = CaseMapper::new().fold_string(&normalized);
    Cow::Owned(normalizer.normalize(&folded).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn quality(query: &str, name: &str) -> Option<MatchQuality> {
        SearchMatcher::new(query).match_name(OsStr::new(name))
    }

    #[test]
    fn distinguishes_filename_match_tiers() {
        for (name, expected) in [
            ("BuDgEt", MatchQuality::ExactName),
            ("Budget.ods", MatchQuality::ExactStem),
            ("Budgeting.txt", MatchQuality::Prefix),
            ("FY2026-budget-final.ods", MatchQuality::AllTokens),
            ("Overbudget.txt", MatchQuality::Substring),
        ] {
            assert_eq!(quality("budget", name), Some(expected), "{name}");
        }
        assert_eq!(quality("budget", "invoice.ods"), None);
        assert_eq!(quality("", "budget"), None);
        assert_eq!(quality("   ", "spaces   here"), None);
        assert_eq!(
            quality(" budget ", " budget "),
            Some(MatchQuality::ExactName)
        );
    }

    #[test]
    fn matches_separator_and_word_order_variations() {
        for name in ["FY2026-budget-final.ods", "FY2026_final_budget.ods"] {
            assert_eq!(quality("budget final", name), Some(MatchQuality::AllTokens));
        }
        assert_eq!(quality("budget final", "budgeting-final.ods"), None);
        assert_eq!(quality("budget final", "budget-draft.ods"), None);
    }

    #[test]
    fn preserves_significant_punctuation_and_normalizes_unicode() {
        assert_eq!(quality("C++", "C++_計画.txt"), Some(MatchQuality::Prefix));
        assert_eq!(quality("C++", "C_plus_plus.txt"), None);
        assert_eq!(
            quality("archive.tar", "archive.tar.gz"),
            Some(MatchQuality::ExactStem)
        );
        assert_eq!(
            quality(".tar.gz", "archive.tar.gz"),
            Some(MatchQuality::Substring)
        );
        assert_eq!(
            quality("__", "report__2026.txt"),
            Some(MatchQuality::Substring)
        );
        assert_eq!(
            quality("RÉSUMÉ", "re\u{301}sume\u{301}.txt"),
            Some(MatchQuality::ExactStem)
        );
        assert_eq!(quality("STRASSE", "Straße"), Some(MatchQuality::ExactName));
    }

    #[test]
    fn relevance_keeps_the_old_exact_name_in_the_first_window() {
        let matcher = SearchMatcher::new("budget");
        let mut candidates = vec![RankKey::new(
            PathBuf::from("budget"),
            matcher.match_name(OsStr::new("budget")).unwrap(),
            Some(UNIX_EPOCH),
        )];
        for index in 0..221 {
            let name = format!("budget-scratch-{index:03}.ods");
            candidates.push(RankKey::new(
                PathBuf::from(&name),
                matcher.match_name(OsStr::new(&name)).unwrap(),
                Some(UNIX_EPOCH + Duration::from_secs(index + 1)),
            ));
        }

        candidates.sort_by(|a, b| a.compare(b, SearchOrder::Relevance));
        assert_eq!(candidates[0].path, Path::new("budget"));
        candidates.sort_by(|a, b| a.compare(b, SearchOrder::Modified));
        assert!(
            !candidates[..200]
                .iter()
                .any(|key| key.path == Path::new("budget"))
        );
    }

    #[test]
    fn breaks_ties_by_name_and_original_path() {
        let later = UNIX_EPOCH + Duration::from_secs(1);
        let first = RankKey::new("a/Same.txt".into(), MatchQuality::Prefix, Some(later));
        let second = RankKey::new("b/same.txt".into(), MatchQuality::Prefix, Some(later));
        let trailing = RankKey::new("c/zero.txt".into(), MatchQuality::ExactName, None);

        for order in [
            SearchOrder::Relevance,
            SearchOrder::Name,
            SearchOrder::Modified,
        ] {
            assert_eq!(first.compare(&second, order), Ordering::Less);
            assert_eq!(second.compare(&first, order), Ordering::Greater);
        }
        assert_eq!(
            first.compare(&trailing, SearchOrder::Modified),
            Ordering::Less
        );
        assert_eq!(first.compare(&trailing, SearchOrder::Name), Ordering::Less);
        assert_eq!(
            first.compare(&trailing, SearchOrder::Relevance),
            Ordering::Greater
        );
    }

    #[test]
    fn name_order_uses_the_supplied_display_name_with_raw_identity_ties() {
        let first = RankKey::with_name(
            "entry-3".into(),
            OsStr::new("File 2"),
            MatchQuality::Prefix,
            None,
        );
        let second = RankKey::with_name(
            "entry-1".into(),
            OsStr::new("File 10"),
            MatchQuality::Prefix,
            None,
        );
        let same_name = RankKey::with_name(
            "entry-0".into(),
            OsStr::new("File 2"),
            MatchQuality::Prefix,
            None,
        );
        assert_eq!(first.compare(&second, SearchOrder::Name), Ordering::Less);
        assert_eq!(
            first.compare(&same_name, SearchOrder::Name),
            Ordering::Greater
        );
    }

    #[test]
    fn name_order_uses_the_file_list_numeric_collation() {
        let first = RankKey::new("file2.txt".into(), MatchQuality::Prefix, None);
        let second = RankKey::new("file10.txt".into(), MatchQuality::Prefix, None);
        assert_eq!(first.compare(&second, SearchOrder::Name), Ordering::Less);
    }

    #[cfg(unix)]
    #[test]
    fn invalid_utf8_can_match_without_collapsing_distinct_paths() {
        use std::os::unix::ffi::OsStrExt;

        let name = OsStr::from_bytes(b"byte-name-\xff");
        let lossy_display = name.to_string_lossy();
        let matcher = SearchMatcher::new("byte-name-");
        let invalid_quality = matcher.match_name(name).unwrap();
        let same_label_quality = matcher
            .match_name(OsStr::new(lossy_display.as_ref()))
            .unwrap();
        let invalid = RankKey::new(name.into(), invalid_quality, None);
        let same_label = RankKey::new(lossy_display.as_ref().into(), same_label_quality, None);

        assert_eq!(invalid_quality, MatchQuality::Prefix);
        assert_eq!(invalid_quality, same_label_quality);
        assert_ne!(
            invalid.compare(&same_label, SearchOrder::Name),
            Ordering::Equal
        );
    }
}
