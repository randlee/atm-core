//! Fail-closed singleton checks owned by the Tokio/Axum daemon bootstrap.
//!
//! The account-scoped owner lock is authoritative among daemon-process-local
//! guards. Process tables and network endpoints are host-wide and would
//! incorrectly couple distinct OS accounts or container hosts.

/// A duplicate daemon is a product-integrity violation, not a recoverable
/// availability condition. The caller must have already recorded the typed
/// error that led here; abort prevents a compromised server from serving.
pub(crate) fn abort_for_singleton_violation<T: std::fmt::Display>(violation: T) -> ! {
    tracing::error!(target: "atm_daemon_bootstrap::singleton", %violation, "ATM daemon singleton violation; aborting immediately");
    std::process::abort();
}

#[cfg(test)]
mod tests {
    use super::abort_for_singleton_violation;

    #[test]
    fn singleton_violation_abort_has_never_returning_type() {
        let _: fn(&'static str) -> ! = abort_for_singleton_violation::<&'static str>;
    }
}
