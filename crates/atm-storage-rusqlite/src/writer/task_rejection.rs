//! Typed task-rejection construction shared by the writer paths.

use sc_error::Error;

pub(super) fn task_not_found(detail: impl std::fmt::Display) -> Error {
    atm_error::from_code_with_defaults(atm_error::ATM_TASK_NOT_FOUND, detail.to_string())
}

pub(super) fn task_already_closed(detail: impl std::fmt::Display) -> Error {
    atm_error::from_code_with_defaults(atm_error::ATM_TASK_ALREADY_CLOSED, detail.to_string())
}

pub(super) fn task_already_active(detail: impl std::fmt::Display) -> Error {
    atm_error::from_code_with_defaults(atm_error::ATM_TASK_ALREADY_ACTIVE, detail.to_string())
}

pub(super) fn task_not_counterparty(detail: impl std::fmt::Display) -> Error {
    atm_error::from_code_with_defaults(atm_error::ATM_TASK_NOT_COUNTERPARTY, detail.to_string())
}

pub(super) fn task_stale_counterparty(detail: impl std::fmt::Display) -> Error {
    atm_error::from_code_with_defaults(atm_error::ATM_TASK_STALE_COUNTERPARTY, detail.to_string())
}

pub(super) fn task_move_invalid(detail: impl std::fmt::Display) -> Error {
    atm_error::from_code_with_defaults(atm_error::ATM_TASK_MOVE_INVALID, detail.to_string())
}

pub(super) fn task_max_active_reached(
    detail: impl std::fmt::Display,
    recovery: impl std::fmt::Display,
) -> Error {
    atm_error::atm_task_max_active_reached(detail.to_string(), recovery.to_string())
}

pub(super) fn is_task_rejection(code: sc_error::Code) -> bool {
    [
        atm_error::ATM_TASK_NOT_FOUND,
        atm_error::ATM_TASK_ALREADY_ACTIVE,
        atm_error::ATM_TASK_ALREADY_CLOSED,
        atm_error::ATM_TASK_NOT_COUNTERPARTY,
        atm_error::ATM_TASK_STALE_COUNTERPARTY,
        atm_error::ATM_TASK_MOVE_INVALID,
        atm_error::ATM_TASK_MAX_ACTIVE_REACHED,
    ]
    .contains(&code)
}
