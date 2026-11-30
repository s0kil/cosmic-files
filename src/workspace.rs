// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};

use crate::saved_search::{SavedSearchId, SavedSearchRoot};
use crate::tab::{HeadingOptions, View};

const VERSION: u32 = 1;
pub(crate) const MAX_WORKSPACE_TABS: usize = 32;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceSnapshot {
    version: u32,
    pub(crate) active: usize,
    pub(crate) tabs: Vec<WorkspaceTab>,
    #[serde(default)]
    pub(crate) split: Option<[usize; 2]>,
}

impl WorkspaceSnapshot {
    pub(crate) fn new(tabs: Vec<WorkspaceTab>, active: usize) -> Option<Self> {
        if tabs.is_empty() {
            return None;
        }
        Some(Self {
            version: VERSION,
            active,
            tabs,
            split: None,
        })
    }

    pub(crate) fn supported(&self) -> bool {
        self.version == VERSION
            && !self.tabs.is_empty()
            && self.tabs.len() <= MAX_WORKSPACE_TABS
            && self.active < self.tabs.len()
    }

    pub(crate) fn split_pair(&self) -> Option<[usize; 2]> {
        self.split.filter(|&[left, right]| {
            left != right
                && left < self.tabs.len()
                && right < self.tabs.len()
                && (self.active == left || self.active == right)
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct WorkspaceTab {
    pub locator: WorkspaceLocator,
    pub title: String,
    pub view: View,
    pub sort: (HeadingOptions, bool),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum WorkspaceLocator {
    Folder(SavedSearchRoot),
    SavedSearch(SavedSearchId),
    Recents,
    Trash,
}

#[cfg(test)]
mod tests {
    use cosmic::cosmic_config::{Config, ConfigGet, ConfigSet};

    use super::*;

    #[test]
    fn unsupported_workspace_cannot_be_restored() {
        let tab = WorkspaceTab {
            locator: WorkspaceLocator::Recents,
            title: "Recents".into(),
            view: View::List,
            sort: (HeadingOptions::Modified, false),
        };
        let mut snapshot = WorkspaceSnapshot::new(vec![tab], 0).unwrap();
        assert!(snapshot.supported());
        snapshot.active = 1;
        assert!(!snapshot.supported());
        snapshot.active = 0;
        snapshot.version += 1;
        assert!(!snapshot.supported());
        assert!(WorkspaceSnapshot::new(Vec::new(), 0).is_none());
    }

    #[test]
    fn restore_accepts_distinct_panes_and_ignores_invalid_layouts() {
        let tab = WorkspaceTab {
            locator: WorkspaceLocator::Recents,
            title: "Recents".into(),
            view: View::List,
            sort: (HeadingOptions::Name, true),
        };
        let mut snapshot = WorkspaceSnapshot::new(vec![tab.clone(), tab.clone(), tab], 1).unwrap();
        assert_eq!(snapshot.split_pair(), None);
        for split in [[0, 0], [0, 2], [1, 3]] {
            snapshot.split = Some(split);
            assert!(snapshot.supported());
            assert_eq!(snapshot.split_pair(), None);
        }
        snapshot.split = Some([2, 1]);
        assert_eq!(snapshot.split_pair(), Some([2, 1]));
    }

    #[test]
    fn old_workspace_state_without_split_still_loads() -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct LegacySnapshot {
            version: u32,
            active: usize,
            tabs: Vec<WorkspaceTab>,
        }

        let fixture = tempfile::tempdir()?;
        let config = Config::with_custom_path("workspace-test", 1, fixture.path().to_path_buf())?;
        let legacy = LegacySnapshot {
            version: VERSION,
            active: 0,
            tabs: vec![WorkspaceTab {
                locator: WorkspaceLocator::Recents,
                title: "Recents".into(),
                view: View::List,
                sort: (HeadingOptions::Name, true),
            }],
        };
        config.set("workspace", Some(legacy))?;
        let current = config
            .get_local::<Option<WorkspaceSnapshot>>("workspace")?
            .unwrap();
        assert!(current.supported());
        assert_eq!(current.split_pair(), None);
        Ok(())
    }
}
