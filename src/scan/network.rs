use std::io;

use crate::config::IconSizes;
use crate::item::Item;
use crate::mounter::MOUNTERS;

pub fn scan_network(uri: &str, sizes: IconSizes) -> Vec<Item> {
    scan_network_checked(uri, sizes).unwrap_or_default()
}

pub(crate) fn scan_network_checked(uri: &str, sizes: IconSizes) -> io::Result<Vec<Item>> {
    let mut error = io::ErrorKind::Unsupported;
    for mounter in MOUNTERS.values() {
        match mounter.network_scan(uri, sizes) {
            Some(Ok(items)) => return Ok(items),
            Some(Err(err)) => {
                log::warn!("failed to scan {uri:?}: {err}");
                error = io::ErrorKind::NotConnected;
            }
            None => {}
        }
    }
    Err(io::Error::from(error))
}
