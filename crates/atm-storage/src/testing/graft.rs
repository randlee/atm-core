//! Deterministic register/lookup fixture, not a durable lease backend.

use crate::contract::{
    AsyncGraftReceiverEndpointStore, GraftEndpointStoreError, GraftReceiverEndpointStore,
    GraftReceiverLease, GraftReceiverRegistration, sealed,
};
use crate::{AgentName, OwnerGeneration, TeamName};
use chrono::{DateTime, Utc};
use std::{collections::BTreeMap, sync::Mutex, time::Duration};

/// In-memory fixture supporting registration and immediate lookup only.
#[derive(Default)]
pub struct InMemoryGraftReceiverEndpointStore(
    Mutex<BTreeMap<(TeamName, AgentName), GraftReceiverLease>>,
);

fn unsupported() -> GraftEndpointStoreError {
    GraftEndpointStoreError::storage(&atm_error::atm_daemon_unavailable_default(
        "in-memory graft fixture supports register and lookup only",
    ))
}

impl sealed::Sealed for InMemoryGraftReceiverEndpointStore {}
impl GraftReceiverEndpointStore for InMemoryGraftReceiverEndpointStore {
    fn register(
        &self,
        registration: &GraftReceiverRegistration,
        now: DateTime<Utc>,
    ) -> Result<(), GraftEndpointStoreError> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                (registration.team.clone(), registration.agent.clone()),
                GraftReceiverLease {
                    endpoint: registration.endpoint,
                    capability: registration.capability.clone(),
                    owner_generation: registration.owner_generation.clone(),
                    registered_at: now,
                    last_seen_at: now,
                    unreachable_since: None,
                },
            );
        Ok(())
    }
    fn lookup(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Result<Option<GraftReceiverLease>, GraftEndpointStoreError> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(team.clone(), agent.clone()))
            .cloned())
    }
    fn refresh(
        &self,
        _: &TeamName,
        _: &AgentName,
        _: &OwnerGeneration,
        _: DateTime<Utc>,
    ) -> Result<(), GraftEndpointStoreError> {
        Err(unsupported())
    }
    fn unregister(
        &self,
        _: &TeamName,
        _: &AgentName,
        _: &OwnerGeneration,
    ) -> Result<(), GraftEndpointStoreError> {
        Err(unsupported())
    }
    fn mark_unreachable(
        &self,
        _: &TeamName,
        _: &AgentName,
        _: &OwnerGeneration,
        _: DateTime<Utc>,
    ) -> Result<(), GraftEndpointStoreError> {
        Err(unsupported())
    }
}
#[async_trait::async_trait]
impl AsyncGraftReceiverEndpointStore for InMemoryGraftReceiverEndpointStore {
    async fn lookup_with_deadline_async(
        &self,
        team: &TeamName,
        agent: &AgentName,
        _: Duration,
    ) -> Result<Option<GraftReceiverLease>, GraftEndpointStoreError> {
        self.lookup(team, agent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    #[test]
    fn registration_supports_immediate_async_hit_and_miss() {
        let store = InMemoryGraftReceiverEndpointStore::default();
        let now = "2030-01-01T00:00:00Z".parse().expect("timestamp");
        let registration = GraftReceiverRegistration {
            team: "team".parse().expect("team"),
            agent: "agent".parse().expect("agent"),
            endpoint: "127.0.0.1:1234".parse().expect("endpoint"),
            capability: crate::LocalCapability::parse_base64url(
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            )
            .expect("capability"),
            owner_generation: OwnerGeneration::new("01J00000000000000000000001").expect("owner"),
        };
        store.register(&registration, now).expect("register");
        let mut context = Context::from_waker(Waker::noop());
        let mut hit = std::pin::pin!(store.lookup_with_deadline_async(
            &registration.team,
            &registration.agent,
            Duration::ZERO
        ));
        let Poll::Ready(Ok(Some(lease))) = hit.as_mut().poll(&mut context) else {
            panic!("lookup must complete immediately")
        };
        assert_eq!(lease.endpoint, registration.endpoint);
        assert_eq!(lease.capability, registration.capability);
        assert_eq!(lease.owner_generation, registration.owner_generation);
        assert_eq!(lease.registered_at, now);
        assert_eq!(lease.last_seen_at, now);
        assert_eq!(lease.unreachable_since, None);
        let other = "other".parse().expect("agent");
        let mut miss = std::pin::pin!(store.lookup_with_deadline_async(
            &registration.team,
            &other,
            Duration::ZERO
        ));
        assert!(matches!(
            miss.as_mut().poll(&mut context),
            Poll::Ready(Ok(None))
        ));
        assert!(
            store
                .refresh(
                    &registration.team,
                    &registration.agent,
                    &registration.owner_generation,
                    now
                )
                .is_err()
        );
    }
}
