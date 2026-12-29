use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    if version_requested(std::env::args().nth(1).as_deref()) {
        println!("{}", version_string());
        return ExitCode::SUCCESS;
    }

    match atm_daemon_bootstrap::run_replacement_daemon().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", atm_error::render(&error));
            ExitCode::from(replacement_exit_code(&error))
        }
    }
}

fn version_requested(argument: Option<&str>) -> bool {
    matches!(argument, Some("--version" | "-V"))
}

fn version_string() -> String {
    format!("atm-daemon {}", env!("CARGO_PKG_VERSION"))
}

fn replacement_exit_code(error: &sc_error::Error) -> u8 {
    if atm_error::DAEMON_USAGE_EXIT_CODES
        .iter()
        .any(|code| error.is(*code))
    {
        64
    } else if error.is(atm_error::ATM_DAEMON_UNAVAILABLE) {
        70
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::{replacement_exit_code, version_requested, version_string};

    #[test]
    fn replacement_exit_codes_preserve_the_original_code_set() {
        let expected = [
            atm_error::ATM_MESSAGE_VALIDATION_FAILED,
            atm_error::ATM_TASK_NOT_FOUND,
            atm_error::ATM_TASK_ALREADY_ACTIVE,
            atm_error::ATM_TASK_ALREADY_CLOSED,
            atm_error::ATM_TASK_NOT_COUNTERPARTY,
            atm_error::ATM_TASK_STALE_COUNTERPARTY,
            atm_error::ATM_TASK_MOVE_INVALID,
            atm_error::ATM_TASK_MAX_ACTIVE_REACHED,
            atm_error::ATM_PEER_WIRE_MODE_INVALID,
            atm_error::ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN,
            atm_error::ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED,
            atm_error::ATM_HOOK_MODULE_INVALID,
            atm_error::ATM_CRON_EXPR_INVALID,
            atm_error::ATM_CRON_TRIGGER_DELAY_INVALID,
            atm_error::ATM_HOOK_REFUSED,
            atm_error::ATM_CONFIG_PARSE_FAILED,
            atm_error::ATM_CONFIG_HOME_UNAVAILABLE,
            atm_error::ATM_DAEMON_SERVING_STATE_REJECTED,
        ];
        assert_eq!(atm_error::DAEMON_USAGE_EXIT_CODES.len(), expected.len());
        for &code in atm_error::ALL {
            let error = sc_error::Error::from_code(code, "test failure");
            let exit = if expected.contains(&code) {
                64
            } else if code == atm_error::ATM_DAEMON_UNAVAILABLE {
                70
            } else {
                1
            };
            assert_eq!(replacement_exit_code(&error), exit, "{}", code.wire());
        }
    }

    #[test]
    fn version_string_matches_the_binary_contract() {
        assert_eq!(
            version_string(),
            format!("atm-daemon {}", env!("CARGO_PKG_VERSION"))
        );
        assert!(version_requested(Some("--version")));
        assert!(version_requested(Some("-V")));
        assert!(!version_requested(Some("--help")));
        assert!(!version_requested(None));
    }
}
