use super::*;

pub(super) type UnregisteredCounts = std::collections::HashMap<crate::types::SessionId, usize>;

impl LocalServiceRuntime {
    /// Reserve an unregistered send atomically with session registration.
    pub fn reserve_unregistered_send(
        &self,
        session: &crate::types::SessionId,
    ) -> Result<(), Error> {
        let mut counts = self
            .session_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.session_owner(session, false) {
            Ok(_) => {
                return Err(atm_error::atm_identity_conflict(
                    "session is already registered",
                ));
            }
            Err(error) if !error.is(atm_error::ATM_IDENTITY_UNAVAILABLE) => return Err(error),
            Err(_) => {}
        }
        let count = counts.entry(session.clone()).or_default();
        if *count >= 10 {
            return Err(atm_error::atm_unregistered_limit_reached());
        }
        *count += 1;
        Ok(())
    }
}
