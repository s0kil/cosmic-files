mod desktop;
mod network;
mod path;
mod recents;
mod search;

pub use self::desktop::scan_desktop;
pub use self::network::scan_network;
pub(crate) use self::network::scan_network_checked;
pub(crate) use self::path::scan_path_checked;
pub use self::path::{parse_hidden_file, scan_path};
pub use self::recents::{has_recents, scan_recents, uri_to_path};
pub(crate) use self::search::SearchRun;
pub use self::search::{
    SearchFilter, SearchKind, SearchModified, SearchPhase, SearchSource, SearchTraversal,
    SearchUpdate, scan_search,
};
