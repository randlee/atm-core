use atm_storage::{
    CronCommitResult, CronGeneration, CronRunTransition, CronScheduleId, CronTransitionWrite,
    IsoTimestamp,
};
use atm_storage_rusqlite::SqliteStorageBackend;

pub fn commit(
    backend: &SqliteStorageBackend,
    id: CronScheduleId,
    generation: CronGeneration,
    at: IsoTimestamp,
    transition: CronRunTransition,
) -> CronCommitResult {
    backend
        .cron_transition_store()
        .commit(CronTransitionWrite {
            id,
            generation,
            at,
            transition,
            outputs: vec![],
        })
        .expect("commit cron transition")
}
