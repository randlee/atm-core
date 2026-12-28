use std::thread;
use std::time::{Duration, Instant};

use sc_error::Error;

pub(crate) const DEFAULT_WAIT_POLL_INTERVAL: Duration = Duration::from_millis(100);

pub fn wait_for_eligible_message<T, FLoad, FEligible>(
    timeout_secs: u64,
    mut load_messages: FLoad,
    is_eligible: FEligible,
) -> Result<bool, Error>
where
    FLoad: FnMut() -> Result<Vec<T>, Error>,
    FEligible: Fn(&[T]) -> Result<bool, Error>,
{
    let timeout = Duration::from_secs(timeout_secs);
    let start = Instant::now();

    loop {
        if start.elapsed() >= timeout {
            return Ok(false);
        }

        let messages = load_messages()?;
        if is_eligible(&messages)? {
            return Ok(true);
        }

        thread::sleep(DEFAULT_WAIT_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::wait_for_eligible_message;
    use sc_error::Error;

    #[test]
    fn wait_for_eligible_message_propagates_eligibility_errors() {
        let error = wait_for_eligible_message(
            1,
            || Ok(vec![1_u8]),
            |_| {
                Err(atm_error::atm_mailbox_read_failed(
                    "simulated durable reload failure",
                ))
            },
        )
        .expect_err("eligibility errors should propagate");

        assert!(error.is(atm_error::ATM_MAILBOX_READ_FAILED));
        assert!(atm_error::render(&error).contains("simulated durable reload failure"));
    }
}
