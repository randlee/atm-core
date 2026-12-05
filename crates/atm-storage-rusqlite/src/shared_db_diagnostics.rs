//! SQLite diagnostic sampling kept separate from the durable writer surface.

use crate::reader_pool::ReaderLanesMetricsSnapshot;
use crate::shared_db::SharedDb;

impl SharedDb {
    pub(crate) fn reader_lane_metrics(&self) -> ReaderLanesMetricsSnapshot {
        ReaderLanesMetricsSnapshot::from_lanes([self.read_pool.metrics()])
    }
}
