use sc_error::Error;

use crate::service_runtime::LocalServiceRuntime;
use atm_storage::GraftEndpointStoreError;

/// Invoke a closure with the installed retained local runtime.
#[doc(hidden)]
pub fn with_default_local_service_runtime<T>(
    f: impl FnOnce(&LocalServiceRuntime) -> Result<T, Error>,
) -> Result<T, Error> {
    let runtime = crate::service_runtime_store::default_runtime()?;
    f(&runtime)
}

/// Maps graft storage failures to the canonical ATM error contract.
pub fn graft_store_error(error: GraftEndpointStoreError) -> Error {
    match error {
        GraftEndpointStoreError::NotOwner => atm_error::from_code_with_defaults(
            atm_error::ATM_GRAFT_RECEIVER_NOT_OWNER,
            "graft receiver lease is owned by another generation",
        ),
        GraftEndpointStoreError::Absent => atm_error::from_code_with_defaults(
            atm_error::ATM_GRAFT_RECEIVER_NOT_REGISTERED,
            "graft receiver lease is absent; re-announcement required",
        ),
        GraftEndpointStoreError::AlreadyActive => atm_error::atm_message_validation_failed_default(
            "graft receiver lease is already active",
        ),
        GraftEndpointStoreError::Storage {
            code,
            message,
            cause,
        } => {
            let error = atm_error::from_code_with_defaults(code, message);
            match cause {
                Some(cause) => error.with_source(cause),
                None => error,
            }
        }
    }
}
