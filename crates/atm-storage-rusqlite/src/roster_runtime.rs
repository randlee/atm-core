//! Write-through, RAM-backed roster mirror.
//!
//! This module owns the concrete [`RosterStore`] decorator that keeps a
//! runtime-owned in-memory roster mirror synchronized with every durable
//! roster write, plus the [`RosterRuntimeMirror`] handle every roster
//! consumer reads through after startup hydration.
//!
//! Design ruling: every roster durable write updates RAM in the same
//! operation; ephemeral per-member state (e.g. Herdr wake-pending) lives
//! only in RAM and mutates on accepted observations; every roster consumer
//! reads RAM, never the durable store, outside of startup hydration or an
//! explicit control-plane reload. The ephemeral member record is also the
//! sole owner of heartbeat/Herdr lifecycle state; RuntimeHealth only projects
//! it. A read racing a concurrent mutation is
//! intentionally not ordered beyond memory safety.
//!
//! This decorator is backend-agnostic (it wraps any `Arc<dyn RosterStore>`),
//! but boundary policy (`boundaries/atm-storage-rusqlite/roster-store-sqlite.toml`)
//! authorizes this crate as the sole implementation site for the write-through
//! `RosterStore` impl; construct it only through
//! [`build_write_through_roster`], which every composition root (including
//! test-support callers) must use instead of hand-rolling an equivalent type.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

use atm_storage::contract::{
    AppSessionBinding, CallerPidObservation, HarnessIdentity, HarnessProcessStatus,
    HarnessReportOutcome, RosterMember, RosterMemberEphemeralState, RosterRuntimeMirror,
    RosterRuntimeMutationOutcome, RosterRuntimeObservation, RosterRuntimeObservationUpdate,
    RuntimeMemberState, StoredAppSessionBindings,
};
use atm_storage::types::{AgentName, TeamName};
use atm_storage::{RosterSnapshot, RosterStore, WriteThroughRosterStore};
use sc_error::Error;

/// One team's write-through roster mirror: the durable roster columns plus
/// the ephemeral per-member state layered on top of them. The whole record
/// is replaced as one `Arc` on every mutation, so readers observe either the
/// entries-before or the entries-after a write, never a torn mix of the two.
#[derive(Clone, Debug, Default)]
struct TeamRosterRecord {
    entries: Arc<[RosterMember]>,
    ephemeral: Arc<BTreeMap<AgentName, RosterMemberEphemeralState>>,
}

impl TeamRosterRecord {
    fn from_durable(entries: Vec<RosterMember>) -> Self {
        let ephemeral = entries
            .iter()
            .map(|entry| {
                (
                    entry.agent_name.clone(),
                    RosterMemberEphemeralState::default(),
                )
            })
            .collect();
        Self {
            entries: entries.into(),
            ephemeral: Arc::new(ephemeral),
        }
    }

    /// Builds the record a durable roster replacement produces: retained
    /// members keep their ephemeral state, new members start with the
    /// default (empty) ephemeral state, and removed members' ephemeral state
    /// is dropped with them.
    fn replaced_with(&self, members: &[RosterMember]) -> Self {
        let ephemeral = members
            .iter()
            .map(|member| {
                let state = self
                    .ephemeral
                    .get(&member.agent_name)
                    .cloned()
                    .unwrap_or_default();
                (member.agent_name.clone(), state)
            })
            .collect();
        Self {
            entries: members.to_vec().into(),
            ephemeral: Arc::new(ephemeral),
        }
    }
}

/// Runtime-owned, write-through in-memory roster mirror: one record per
/// team, holding durable roster columns plus the ephemeral state columns
/// that never appear in the database.
///
/// Locking is two-level and per-team: the outer map lock is held only long
/// enough to look up (or insert/remove) one team's record `Arc`; the actual
/// mutation happens on that team's own inner lock. An ephemeral update, or a
/// durable-write RAM sync, for one team therefore never blocks a read or
/// mutation for any other team.
#[derive(Default)]
struct RosterRuntimeState {
    teams: RwLock<BTreeMap<TeamName, Arc<RwLock<TeamRosterRecord>>>>,
    writes: Mutex<BTreeMap<TeamName, Weak<Mutex<()>>>>,
}

impl RosterRuntimeState {
    fn write_lock(&self, team: &TeamName) -> Arc<Mutex<()>> {
        let mut writes = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lock) = writes.get(team).and_then(Weak::upgrade) {
            return lock;
        }
        writes.retain(|_, lock| lock.strong_count() != 0);
        let lock = Arc::new(Mutex::new(()));
        writes.insert(team.clone(), Arc::downgrade(&lock));
        lock
    }

    fn team_lock(&self, team: &TeamName) -> Option<Arc<RwLock<TeamRosterRecord>>> {
        let teams = self
            .teams
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        teams.get(team).cloned()
    }

    fn team_lock_or_insert(&self, team: &TeamName) -> Arc<RwLock<TeamRosterRecord>> {
        if let Some(existing) = self.team_lock(team) {
            return existing;
        }
        let mut teams = self
            .teams
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            teams
                .entry(team.clone())
                .or_insert_with(|| Arc::new(RwLock::new(TeamRosterRecord::default()))),
        )
    }

    /// Seeds one team's record straight from a durable read. Used only at
    /// startup hydration and at an explicit reload re-hydration; never on a
    /// per-request or per-tick path.
    fn hydrate(&self, team: &TeamName, entries: Vec<RosterMember>) {
        let lock = self.team_lock_or_insert(team);
        let mut record = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *record = TeamRosterRecord::from_durable(entries);
    }

    /// Discards every team's RAM state. Used only immediately before a
    /// reload re-hydration so a team removed durably out-of-band cannot
    /// survive in RAM past the reload.
    fn clear(&self) {
        let mut teams = self
            .teams
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        teams.clear();
    }

    /// Replaces one team's *durable* roster columns in RAM in the same
    /// operation as the durable write that produced `members`. An empty
    /// roster drops the team entirely, mirroring the durable store's
    /// `list_teams` semantics (a team with zero roster rows is not
    /// enumerable).
    fn replace_roster(&self, team: &TeamName, members: &[RosterMember]) {
        if members.is_empty() {
            let mut teams = self
                .teams
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            teams.remove(team);
            return;
        }
        let lock = self.team_lock_or_insert(team);
        let mut record = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *record = record.replaced_with(members);
    }
}

fn apply_runtime_observation(
    update: &RosterRuntimeObservationUpdate,
    runtime: &mut RosterRuntimeObservation,
) -> RosterRuntimeMutationOutcome {
    if update.source() == atm_storage::contract::RuntimeObservationSource::HerdrPoll {
        let previous_state = runtime
            .herdr_status
            .map_or(runtime.state, |value| value.status);
        let state_changed = update
            .state()
            .is_some_and(|status| status != previous_state);
        if let Some(status) = update.state() {
            let changed_at = runtime
                .herdr_status
                .filter(|previous| previous.status == status)
                .map_or(update.observed_at(), |previous| previous.changed_at);
            runtime.herdr_status = Some(atm_storage::contract::HerdrStatusObservation {
                status,
                observed_at: update.observed_at(),
                changed_at,
                absent_since: None,
            });
            runtime.revision = runtime.revision.next();
        } else if update.is_herdr_absent() {
            let previous = runtime.herdr_status;
            runtime.herdr_status = Some(atm_storage::contract::HerdrStatusObservation {
                status: previous.map_or(RuntimeMemberState::Unknown, |value| value.status),
                observed_at: update.observed_at(),
                changed_at: previous.map_or(update.observed_at(), |value| value.changed_at),
                absent_since: Some(
                    previous
                        .and_then(|value| value.absent_since)
                        .unwrap_or(update.observed_at()),
                ),
            });
            runtime.revision = runtime.revision.next();
        } else {
            runtime.herdr_status = None;
        }
        return RosterRuntimeMutationOutcome {
            agent: update.agent().clone(),
            previous_state,
            current: runtime.clone(),
            state_changed,
        };
    }
    let previous_state = runtime.state;
    let state_changed = update.state().is_some_and(|next| next != runtime.state);

    runtime.availability = update.availability();
    runtime.last_observation_attempt_by = Some(update.source());
    runtime.last_observation_attempt_at = Some(update.observed_at());
    if let Some(next_state) = update.state() {
        runtime.revision = runtime.revision.next();
        runtime.last_observed_by = Some(update.source());
        runtime.last_observed_at = Some(update.observed_at());
        runtime.state = next_state;
        if state_changed {
            runtime.state_changed_by = Some(update.source());
            runtime.state_changed_at = Some(update.observed_at());
        }
        if next_state == RuntimeMemberState::Active {
            runtime.last_active_at = Some(update.observed_at());
        }
    }
    RosterRuntimeMutationOutcome {
        agent: update.agent().clone(),
        previous_state,
        current: runtime.clone(),
        state_changed,
    }
}

#[cfg(test)]
#[test]
fn herdr_polls_preserve_hook_state_and_track_actual_status_changes() {
    use atm_storage::contract::{RosterRuntimeObservationUpdate, RuntimeObservationSource};
    let member: atm_storage::AgentName = "member".parse().unwrap();
    let first = "2027-01-01T00:00:00Z".parse().unwrap();
    let second = "2027-01-01T00:00:01Z".parse().unwrap();
    let third = "2027-01-01T00:00:02Z".parse().unwrap();
    let mut runtime = RosterRuntimeObservation::default();
    apply_runtime_observation(
        &RosterRuntimeObservationUpdate::observed(
            member.clone(),
            RuntimeMemberState::Active,
            RuntimeObservationSource::Heartbeat,
            first,
        ),
        &mut runtime,
    );
    apply_runtime_observation(
        &RosterRuntimeObservationUpdate::herdr_status(
            member.clone(),
            RuntimeMemberState::Idle,
            first,
        ),
        &mut runtime,
    );
    apply_runtime_observation(
        &RosterRuntimeObservationUpdate::herdr_status(
            member.clone(),
            RuntimeMemberState::Idle,
            second,
        ),
        &mut runtime,
    );
    assert_eq!(runtime.state, RuntimeMemberState::Active);
    assert_eq!(runtime.herdr_status.unwrap().observed_at, second);
    assert_eq!(runtime.herdr_status.unwrap().changed_at, first);
    apply_runtime_observation(
        &RosterRuntimeObservationUpdate::herdr_status(
            member.clone(),
            RuntimeMemberState::Blocked,
            third,
        ),
        &mut runtime,
    );
    assert_eq!(runtime.herdr_status.unwrap().changed_at, third);
    assert_eq!(runtime.state, RuntimeMemberState::Active);
    apply_runtime_observation(
        &RosterRuntimeObservationUpdate::herdr_absent(member.clone(), third),
        &mut runtime,
    );
    assert_eq!(runtime.herdr_status.unwrap().absent_since, Some(third));
    assert_eq!(runtime.state, RuntimeMemberState::Active);
    apply_runtime_observation(
        &RosterRuntimeObservationUpdate::herdr_status(member, RuntimeMemberState::Blocked, third),
        &mut runtime,
    );
    assert_eq!(runtime.herdr_status.unwrap().absent_since, None);
}

/// Hydrates the RAM roster mirror from the durable roster store.
///
/// Malformed stored rows are skipped with warnings by the durable store.
/// SQLite read failures abort hydration and return an error instead of leaving
/// RAM silently short of a team for
/// the process lifetime. A partially populated `state` on error is
/// discarded by the caller (startup construction fails outright; an
/// explicit reload clears RAM before retrying hydration, see
/// [`WriteThroughRosterView::reload_from_durable`]).
fn hydrate_roster_runtime_from_durable(
    durable: &Arc<dyn RosterStore + Send + Sync>,
    state: &RosterRuntimeState,
) -> Result<(), Error> {
    let teams = durable.list_teams()?;
    for team in teams {
        let snapshot = durable.load_roster(&team)?;
        state.hydrate(&team, snapshot.members);
    }
    Ok(())
}

/// The single write-through seam for the durable roster store: every write
/// updates the runtime-owned RAM mirror in the same operation, and every
/// read is served from RAM. Construct through [`build_write_through_roster`].
#[derive(Clone)]
struct WriteThroughRosterView {
    durable: Arc<dyn RosterStore + Send + Sync>,
    state: Arc<RosterRuntimeState>,
}

impl atm_storage::contract::sealed::Sealed for WriteThroughRosterView {}

impl RosterStore for WriteThroughRosterView {
    fn load_roster(&self, team: &TeamName) -> Result<RosterSnapshot, Error> {
        Ok(RosterSnapshot {
            team_name: team.clone(),
            members: RosterRuntimeMirror::load_team_roster(self, team),
            refreshed_at: None,
        })
    }

    fn save_roster(&self, roster: &RosterSnapshot) -> Result<StoredAppSessionBindings, Error> {
        let lock = self.state.write_lock(&roster.team_name);
        let _write = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = self.durable.save_roster(roster)?;
        let mut members = roster.members.clone();
        for member in &mut members {
            member.harness_session = stored.get(&member.agent_name).cloned();
        }
        self.state.replace_roster(&roster.team_name, &members);
        Ok(stored)
    }

    fn set_app_session_binding(
        &self,
        team: &TeamName,
        member: &AgentName,
        registration: AppSessionBinding,
    ) -> Result<bool, Error> {
        let lock = self.state.write_lock(team);
        let _write = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let updated = self
            .durable
            .set_app_session_binding(team, member, registration.clone())?;
        if updated && let Some(lock) = self.state.team_lock(team) {
            let mut record = lock.write().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = Arc::make_mut(&mut record.entries)
                .iter_mut()
                .find(|entry| entry.agent_name == *member)
            {
                entry.harness_session = Some(registration);
            }
        }
        Ok(updated)
    }

    fn list_teams(&self) -> Result<Vec<TeamName>, Error> {
        Ok(RosterRuntimeMirror::list_teams(self))
    }
}

impl RosterRuntimeMirror for WriteThroughRosterView {
    fn load_team_roster(&self, team: &TeamName) -> Vec<RosterMember> {
        self.state
            .team_lock(team)
            .map(|lock| {
                lock.read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .entries
                    .to_vec()
            })
            .unwrap_or_default()
    }

    fn load_roster_member(&self, team: &TeamName, agent: &AgentName) -> Option<RosterMember> {
        let lock = self.state.team_lock(team)?;
        let record = lock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        record
            .entries
            .iter()
            .find(|member| &member.agent_name == agent)
            .cloned()
    }

    fn list_teams(&self) -> Vec<TeamName> {
        let teams = self
            .state
            .teams
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        teams.keys().cloned().collect()
    }

    fn ephemeral_state(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Option<RosterMemberEphemeralState> {
        let lock = self.state.team_lock(team)?;
        let record = lock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        record.ephemeral.get(agent).cloned()
    }

    fn report_harness_session(
        &self,
        team: &TeamName,
        member: &AgentName,
        report: HarnessIdentity,
        previous_process: &mut dyn FnMut(&HarnessIdentity) -> HarnessProcessStatus,
    ) -> Option<HarnessReportOutcome> {
        let teams = self
            .state
            .teams
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut roster = teams
            .get(team)?
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let state = Arc::make_mut(&mut roster.ephemeral).get_mut(member)?;
        let sessions = &mut state.runtime.harness_sessions;
        let (old_pid, old_session) = sessions.primary().map_or((None, None), |entry| {
            (entry.pid, Some(entry.session_id.clone()))
        });
        let outcome = sessions.apply(report, previous_process);
        let (pid, session) = sessions
            .primary()
            .map_or((None, None), |entry| (entry.pid, Some(&entry.session_id)));
        if old_pid != pid || old_session.as_ref() != session {
            tracing::info!(event = "roster_runtime_identity_changed", %team, %member,
                source = "Heartbeat", previous_pid = ?old_pid,
                new_pid = ?pid, previous_session_id = ?old_session, new_session_id = ?session,
                pid_mutated = old_pid != pid, session_mutated = old_session.as_ref() != session,
                "canonical roster runtime identity metadata changed");
        }
        Some(outcome)
    }

    fn observe_caller_pid(
        &self,
        team: &TeamName,
        member: &AgentName,
        observation: CallerPidObservation,
    ) {
        let Some(lock) = self.state.team_lock(team) else {
            return;
        };
        let mut roster = lock.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(state) = Arc::make_mut(&mut roster.ephemeral).get_mut(member)
            && state
                .runtime
                .caller_pid_observation
                .is_none_or(|last| last.observed_at <= observation.observed_at)
        {
            state.runtime.caller_pid_observation = Some(observation);
            if let Some(session) = state
                .runtime
                .harness_sessions
                .sessions
                .iter_mut()
                .find(|entry| entry.session_state == atm_storage::contract::SessionState::Running)
                && atm_storage::contract::pid_confirmed(session.pid, observation.pid) == Some(true)
            {
                session.observed_at = session.observed_at.max(observation.observed_at);
            }
        }
    }

    fn with_member_runtime_admission(
        &self,
        team: &TeamName,
        agent: &AgentName,
        operation: &mut dyn FnMut(Option<RosterMemberEphemeralState>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let Some(team_lock) = self.state.team_lock(team) else {
            return operation(None);
        };
        let record = team_lock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        operation(record.ephemeral.get(agent).cloned())
    }

    fn apply_runtime_observations(
        &self,
        team: &TeamName,
        updates: &[RosterRuntimeObservationUpdate],
    ) -> Vec<RosterRuntimeMutationOutcome> {
        if updates.is_empty() {
            return Vec::new();
        }

        // Retain the outer read guard through the per-team mutation. A
        // concurrent roster removal must wait, so every returned outcome is
        // attached to a member that was still in the master roster when the
        // mutation was accepted.
        let teams = self
            .state
            .teams
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(lock) = teams.get(team) else {
            return Vec::new();
        };
        let mut record = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let members = record
            .entries
            .iter()
            .map(|member| member.agent_name.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let mut ephemeral = (*record.ephemeral).clone();
        let mut outcomes = Vec::with_capacity(updates.len());

        for update in updates {
            if !members.contains(update.agent()) {
                continue;
            }
            let runtime = &mut ephemeral.entry(update.agent().clone()).or_default().runtime;
            outcomes.push(apply_runtime_observation(update, runtime));
        }

        record.ephemeral = Arc::new(ephemeral);
        outcomes
    }

    fn load_runtime_observations(
        &self,
        team: &TeamName,
    ) -> Vec<(AgentName, RosterRuntimeObservation)> {
        let teams = self
            .state
            .teams
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(lock) = teams.get(team) else {
            return Vec::new();
        };
        let record = lock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        record
            .entries
            .iter()
            .map(|member| {
                let observation = record
                    .ephemeral
                    .get(&member.agent_name)
                    .map(|state| state.runtime.clone())
                    .unwrap_or_default();
                (member.agent_name.clone(), observation)
            })
            .collect()
    }

    fn set_herdr_wake_pending(&self, team: &TeamName, agent: &AgentName, pending: bool) -> bool {
        let Some(lock) = self.state.team_lock(team) else {
            return false;
        };
        let mut record = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !record
            .entries
            .iter()
            .any(|member| &member.agent_name == agent)
        {
            return false;
        }
        let mut ephemeral = (*record.ephemeral).clone();
        let state = ephemeral.entry(agent.clone()).or_default();
        state.herdr_wake_pending = pending;
        record.ephemeral = Arc::new(ephemeral);
        true
    }

    fn reload_from_durable(&self) -> Result<(), Error> {
        // Fail-closed like startup hydration: clear first, so a caller that
        // ignores an error is never left with a stale-but-plausible mix of
        // pre-reload and partially-reloaded state.
        self.state.clear();
        hydrate_roster_runtime_from_durable(&self.durable, &self.state)
    }
}

/// Builds the write-through roster seam from a durable [`RosterStore`]:
/// hydrates the RAM mirror once (fail-closed), then returns the paired
/// write-through [`RosterStore`] handle and [`RosterRuntimeMirror`] read
/// handle over the same backing state, as one
/// [`WriteThroughRosterStore`].
///
/// This is the only function in the workspace that can produce a
/// [`WriteThroughRosterStore`]: its constructor requires a value
/// implementing both `RosterStore` and `RosterRuntimeMirror`, which only
/// [`WriteThroughRosterView`] does. Composition sites therefore cannot
/// substitute a raw durable roster store -- it fails to compile.
///
/// Every composition root that assembles a durable roster store --
/// production or test -- must call this rather than handing the raw durable
/// store to a roster consumer directly, so every roster read after startup
/// comes from RAM.
///
/// # Errors
/// Returns an error, and installs nothing, if the durable roster store
/// cannot be enumerated or read during hydration.
pub fn build_write_through_roster(
    durable: Arc<dyn RosterStore + Send + Sync>,
) -> Result<WriteThroughRosterStore, Error> {
    let state = Arc::new(RosterRuntimeState::default());
    hydrate_roster_runtime_from_durable(&durable, &state)?;
    Ok(WriteThroughRosterStore::from_write_through_view(Arc::new(
        WriteThroughRosterView { durable, state },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atm_storage::contract::{
        AgentType, RosterHarness, RosterMemberKind, RuntimeObservationAvailability,
        RuntimeObservationSource,
    };
    use atm_storage::types::{IsoTimestamp, SessionId};
    use std::fmt;
    use std::sync::{Arc, Mutex};
    use tracing::{
        Event, Subscriber,
        field::{Field, Visit},
    };
    use tracing_subscriber::layer::{Context, Layer};
    use tracing_subscriber::prelude::*;

    /// Neutral fixture identifiers: the subject under test is the
    /// write-through seam, not any particular team or agent. Production
    /// team/agent names must never appear as test fixture data.
    const TEST_TEAM: &str = "test-team";
    const TEST_AGENT: &str = "test-agent";

    type CapturedFields = Vec<(String, String)>;
    type CapturedEvents = Arc<Mutex<Vec<CapturedFields>>>;

    #[derive(Clone, Default)]
    struct CaptureLayer(CapturedEvents);

    #[derive(Default)]
    struct CaptureVisitor {
        fields: CapturedFields,
    }

    impl Visit for CaptureVisitor {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.fields
                .push((field.name().to_owned(), value.to_owned()));
        }

        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            self.fields
                .push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    impl<S> Layer<S> for CaptureLayer
    where
        S: Subscriber,
    {
        fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
            let mut visitor = CaptureVisitor::default();
            event.record(&mut visitor);
            self.0
                .lock()
                .expect("capture layer lock")
                .push(visitor.fields);
        }
    }

    fn capture_fields<T>(operation: impl FnOnce() -> T) -> (T, Vec<CapturedFields>) {
        let fields = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(CaptureLayer(fields.clone()));
        let result = tracing::subscriber::with_default(subscriber, operation);
        let events = fields.lock().expect("capture layer lock").clone();
        (result, events)
    }

    fn contains_field(event: &[(String, String)], field_name: &str, expected_value: &str) -> bool {
        event
            .iter()
            .any(|(name, value)| name == field_name && value.trim_matches('"') == expected_value)
    }

    struct SavePause {
        read_done: tokio::sync::oneshot::Sender<()>,
        resume: tokio::sync::oneshot::Receiver<()>,
    }

    #[derive(Default)]
    struct FakeDurableRoster {
        rosters: Mutex<BTreeMap<TeamName, Vec<RosterMember>>>,
        save_pause: Mutex<Option<SavePause>>,
        fail_list_teams: std::sync::atomic::AtomicBool,
        fail_load_roster: std::sync::atomic::AtomicBool,
    }

    impl atm_storage::contract::sealed::Sealed for FakeDurableRoster {}

    impl RosterStore for FakeDurableRoster {
        fn load_roster(&self, team: &TeamName) -> Result<RosterSnapshot, Error> {
            if self
                .fail_load_roster
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(atm_error::atm_message_validation_failed_default(
                    "simulated durable roster read failure",
                ));
            }
            let rosters = self.rosters.lock().unwrap();
            Ok(RosterSnapshot {
                team_name: team.clone(),
                members: rosters.get(team).cloned().unwrap_or_default(),
                refreshed_at: None,
            })
        }

        fn save_roster(&self, roster: &RosterSnapshot) -> Result<StoredAppSessionBindings, Error> {
            let mut rosters = self.rosters.lock().unwrap();
            let previous = rosters.remove(&roster.team_name).unwrap_or_default();
            let mut members = roster.members.clone();
            for member in &mut members {
                member.harness_session = previous
                    .iter()
                    .find(|prior| prior.agent_name == member.agent_name)
                    .and_then(|prior| prior.harness_session.clone());
            }
            let stored = members
                .iter()
                .filter_map(|member| {
                    member
                        .harness_session
                        .clone()
                        .map(|registration| (member.agent_name.clone(), registration))
                })
                .collect();
            if !members.is_empty() {
                rosters.insert(roster.team_name.clone(), members);
            }
            drop(rosters);
            if let Some(pause) = self.save_pause.lock().unwrap().take() {
                pause
                    .read_done
                    .send(())
                    .expect("signal saved registrations");
                pause.resume.blocking_recv().expect("resume roster save");
            }
            Ok(stored)
        }

        fn set_app_session_binding(
            &self,
            team: &TeamName,
            member: &AgentName,
            registration: AppSessionBinding,
        ) -> Result<bool, Error> {
            let mut rosters = self.rosters.lock().unwrap();
            let Some(entry) = rosters
                .get_mut(team)
                .and_then(|entries| entries.iter_mut().find(|entry| entry.agent_name == *member))
            else {
                return Ok(false);
            };
            entry.harness_session = Some(registration);
            Ok(true)
        }

        fn list_teams(&self) -> Result<Vec<TeamName>, Error> {
            if self
                .fail_list_teams
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(atm_error::atm_message_validation_failed_default(
                    "simulated durable roster list failure",
                ));
            }
            let rosters = self.rosters.lock().unwrap();
            Ok(rosters.keys().cloned().collect())
        }
    }

    #[tokio::test]
    async fn registration_and_roster_save_are_serialized_through_the_ram_update() {
        use atm_storage::testing::HANG_GUARD;
        use tokio::{sync::oneshot, task::spawn_blocking, time::timeout};

        let durable = Arc::new(FakeDurableRoster::default());
        let state = Arc::new(RosterRuntimeState::default());
        let store = Arc::new(WriteThroughRosterView {
            durable: durable.clone(),
            state: Arc::clone(&state),
        });
        let member = member(TEST_TEAM, TEST_AGENT);
        let team = member.team_name.clone();
        let agent = member.agent_name.clone();
        let stale = RosterSnapshot {
            team_name: team.clone(),
            members: vec![member],
            refreshed_at: None,
        };
        store.save_roster(&stale).expect("seed roster");

        let (read_done, read) = oneshot::channel();
        let (resume, resume_save) = oneshot::channel();
        *durable.save_pause.lock().unwrap() = Some(SavePause {
            read_done,
            resume: resume_save,
        });
        let saving_store = Arc::clone(&store);
        let saving = spawn_blocking(move || saving_store.save_roster(&stale));
        timeout(HANG_GUARD, read)
            .await
            .expect("save snapshots durable state")
            .expect("read signal");
        assert!(
            matches!(
                state.write_lock(&team).try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ),
            "the save must hold its team write lock before updating RAM"
        );

        let registration = AppSessionBinding {
            harness: RosterHarness::ClaudeCode,
            session_id: SessionId::new("claude-app").unwrap(),
        };
        let expected = Some(registration.clone());
        let registering_store = Arc::clone(&store);
        let registering_team = team.clone();
        let (about_to_set, starting) = oneshot::channel();
        let registering = spawn_blocking(move || {
            about_to_set.send(()).expect("signal registration start");
            registering_store.set_app_session_binding(&registering_team, &agent, registration)
        });
        timeout(HANG_GUARD, starting)
            .await
            .expect("registration starts")
            .expect("start signal");
        resume
            .send(())
            .expect("release save after registration starts");
        timeout(HANG_GUARD, saving)
            .await
            .expect("save returns")
            .expect("join save")
            .expect("save succeeds");
        assert!(
            timeout(HANG_GUARD, registering)
                .await
                .expect("registration returns")
                .expect("join registration")
                .expect("registration succeeds")
        );
        assert_eq!(store.load_team_roster(&team)[0].harness_session, expected);
        assert_eq!(
            durable.load_roster(&team).unwrap().members[0].harness_session,
            expected
        );
    }

    fn member(team: &str, agent: &str) -> RosterMember {
        RosterMember {
            harness_session: None,
            team_name: TeamName::from_validated(team.to_string()),
            agent_name: AgentName::from_validated(agent.to_string()),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::ClaudeCode,
            agent_type: AgentType::default(),
            model: Default::default(),
            recipient_pane_id: None,
            metadata_json: Default::default(),
        }
    }

    #[test]
    fn hydrates_existing_durable_teams_at_construction() {
        let durable = Arc::new(FakeDurableRoster::default());
        durable
            .save_roster(&RosterSnapshot {
                team_name: TeamName::from_validated(TEST_TEAM),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let mirror = build_write_through_roster(durable).unwrap().mirror();
        assert_eq!(
            mirror.load_team_roster(&TeamName::from_validated(TEST_TEAM)),
            vec![member(TEST_TEAM, TEST_AGENT)]
        );
    }

    #[test]
    fn construction_fails_closed_when_durable_list_teams_errors() {
        let durable = Arc::new(FakeDurableRoster::default());
        durable
            .fail_list_teams
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let result = build_write_through_roster(durable);
        assert!(result.is_err(), "startup hydration must fail closed");
    }

    #[test]
    fn construction_fails_closed_when_durable_load_roster_errors() {
        let durable = Arc::new(FakeDurableRoster::default());
        durable
            .save_roster(&RosterSnapshot {
                team_name: TeamName::from_validated(TEST_TEAM),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        durable
            .fail_load_roster
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let result = build_write_through_roster(durable);
        assert!(result.is_err(), "startup hydration must fail closed");
    }

    #[test]
    fn save_roster_updates_ram_in_the_same_operation() {
        let durable = Arc::new(FakeDurableRoster::default());
        let roster = build_write_through_roster(durable).unwrap();
        let (store, mirror) = (roster.store(), roster.mirror());
        let team = TeamName::from_validated(TEST_TEAM);
        store
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        assert_eq!(
            mirror.load_team_roster(&team),
            vec![member(TEST_TEAM, TEST_AGENT)]
        );
    }

    #[test]
    fn ephemeral_state_mutates_independently_of_durable_columns() {
        let durable = Arc::new(FakeDurableRoster::default());
        durable
            .save_roster(&RosterSnapshot {
                team_name: TeamName::from_validated(TEST_TEAM),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let mirror = build_write_through_roster(durable).unwrap().mirror();
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        assert_eq!(
            mirror.ephemeral_state(&team, &agent),
            Some(RosterMemberEphemeralState::default())
        );
        assert!(mirror.set_herdr_wake_pending(&team, &agent, true));
        assert_eq!(
            mirror.ephemeral_state(&team, &agent),
            Some(RosterMemberEphemeralState {
                herdr_wake_pending: true,
                ..RosterMemberEphemeralState::default()
            })
        );
    }

    #[test]
    fn runtime_admission_holds_the_epoch_until_the_operation_finishes() {
        let state = Arc::new(RosterRuntimeState::default());
        let view = WriteThroughRosterView {
            durable: Arc::new(FakeDurableRoster::default()),
            state: Arc::clone(&state),
        };
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        state.replace_roster(&team, &[member(TEST_TEAM, TEST_AGENT)]);
        let blocked_at: IsoTimestamp = "2030-01-01T00:00:00Z".parse().expect("blocked epoch");
        view.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Blocked,
                RuntimeObservationSource::HerdrPoll,
                blocked_at,
            )],
        );

        view.with_member_runtime_admission(&team, &agent, &mut |runtime| {
            let runtime = runtime.expect("member remains present");
            assert_eq!(runtime.runtime.state, RuntimeMemberState::Unknown);
            let herdr = runtime.runtime.herdr_status.unwrap();
            assert_eq!(herdr.status, RuntimeMemberState::Blocked);
            assert_eq!(herdr.changed_at, blocked_at);
            let team_lock = state.team_lock(&team).expect("team lock");
            assert!(
                team_lock.try_write().is_err(),
                "a recovery mutation cannot interleave with terminal admission"
            );
            Ok(())
        })
        .expect("admission");

        let team_lock = state.team_lock(&team).expect("team lock");
        assert!(
            team_lock.try_write().is_ok(),
            "the recovery mutation may proceed after terminal admission"
        );
    }

    fn hook_session(pid: u32, session_id: SessionId, observed_at: IsoTimestamp) -> HarnessIdentity {
        use atm_storage::contract::{LaunchKind, SessionState};
        HarnessIdentity {
            harness: RosterHarness::ClaudeCode,
            pid: Some(pid),
            session_id,
            process_started_at: None,
            process_name: None,
            session_state: SessionState::Running,
            launch: LaunchKind::Cli,
            product: None,
            host: None,
            observed_at,
            changed_at: observed_at,
            delivery: Default::default(),
        }
    }

    #[test]
    fn heartbeat_and_herdr_preserve_separate_state_in_accepted_order() {
        let durable = Arc::new(FakeDurableRoster::default());
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        durable
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let mirror = build_write_through_roster(durable).unwrap().mirror();
        let heartbeat_at: IsoTimestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let herdr_at: IsoTimestamp = "2030-01-01T00:00:01Z".parse().unwrap();
        let session = SessionId::new("session-a").unwrap();
        mirror.report_harness_session(
            &team,
            &agent,
            hook_session(41, session.clone(), heartbeat_at),
            &mut |_| HarnessProcessStatus::Unknown,
        );

        let first = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Active,
                RuntimeObservationSource::Heartbeat,
                heartbeat_at,
            )],
        );
        assert_eq!(first.len(), 1);
        assert!(first[0].state_changed);
        assert_eq!(first[0].current.revision.get(), 1);

        let second = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Idle,
                RuntimeObservationSource::HerdrPoll,
                herdr_at,
            )],
        );
        let current = &second[0].current;
        assert_eq!(second[0].previous_state, RuntimeMemberState::Active);
        assert_eq!(current.state, RuntimeMemberState::Active);
        assert_eq!(
            current.herdr_status.unwrap().status,
            RuntimeMemberState::Idle
        );
        assert_eq!(current.revision.get(), 2);
        assert_eq!(
            current.last_observed_by,
            Some(RuntimeObservationSource::Heartbeat)
        );
        assert_eq!(current.last_observed_at, Some(heartbeat_at));
        assert_eq!(current.state_changed_at, Some(heartbeat_at));
        assert_eq!(current.herdr_status.unwrap().observed_at, herdr_at);
        assert_eq!(current.herdr_status.unwrap().changed_at, herdr_at);
        assert_eq!(
            current.harness_sessions.primary().unwrap().pid,
            Some(41),
            "Herdr cannot erase heartbeat identity"
        );
        assert_eq!(
            current.harness_sessions.primary().unwrap().session_id,
            session
        );
        assert_eq!(current.last_active_at, Some(heartbeat_at));
        let without_session_at: IsoTimestamp = "2030-01-01T00:00:02Z".parse().unwrap();
        let third = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Idle,
                RuntimeObservationSource::Heartbeat,
                without_session_at,
            )],
        );
        assert_eq!(third[0].current.revision.get(), 3);
        assert_eq!(
            third[0].current.harness_sessions, current.harness_sessions,
            "absent heartbeat session metadata is a no-op"
        );
        assert_eq!(
            mirror.load_runtime_observations(&team),
            vec![(agent, third[0].current.clone())]
        );
    }

    #[test]
    fn heartbeat_identity_mutation_emits_structured_audit_event_only_on_change() {
        let durable = Arc::new(FakeDurableRoster::default());
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        durable
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let mirror = build_write_through_roster(durable).unwrap().mirror();
        let observed_at: IsoTimestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let report = hook_session(41, SessionId::new("session-a").unwrap(), observed_at);
        let (_, changed_events) = capture_fields(|| {
            mirror.report_harness_session(&team, &agent, report.clone(), &mut |_| {
                HarnessProcessStatus::Unknown
            })
        });
        assert_eq!(changed_events.len(), 1, "identity change emits one event");
        let event = &changed_events[0];
        assert!(contains_field(
            event,
            "event",
            "roster_runtime_identity_changed"
        ));
        assert!(contains_field(event, "team", TEST_TEAM));
        assert!(contains_field(event, "member", TEST_AGENT));
        assert!(contains_field(event, "source", "Heartbeat"));
        assert!(contains_field(event, "pid_mutated", "true"));
        assert!(contains_field(event, "session_mutated", "true"));

        let (_, unchanged_events) = capture_fields(|| {
            mirror.report_harness_session(&team, &agent, report, &mut |_| {
                HarnessProcessStatus::Unknown
            })
        });
        assert!(
            unchanged_events.is_empty(),
            "same identity must not emit a change audit event"
        );
    }

    #[test]
    fn same_herdr_state_refreshes_poll_metadata_and_failed_poll_is_unknown() {
        let durable = Arc::new(FakeDurableRoster::default());
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        durable
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let mirror = build_write_through_roster(durable).unwrap().mirror();
        let first_at: IsoTimestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let refresh_at: IsoTimestamp = "2030-01-01T00:00:01Z".parse().unwrap();
        let failed_at: IsoTimestamp = "2030-01-01T00:00:02Z".parse().unwrap();
        let first = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Idle,
                RuntimeObservationSource::HerdrPoll,
                first_at,
            )],
        );
        let refreshed = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Idle,
                RuntimeObservationSource::HerdrPoll,
                refresh_at,
            )],
        );
        assert!(!refreshed[0].state_changed);
        assert_eq!(refreshed[0].current.revision.get(), 2);
        assert_eq!(
            refreshed[0].current.herdr_status.unwrap().observed_at,
            refresh_at
        );
        assert_eq!(
            refreshed[0].current.herdr_status.unwrap().changed_at,
            first_at
        );
        assert_eq!(first[0].current.state, refreshed[0].current.state);

        let failed = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::unavailable(
                agent.clone(),
                RuntimeObservationSource::HerdrPoll,
                failed_at,
            )],
        );
        assert_eq!(failed[0].current.state, RuntimeMemberState::Unknown);
        assert_eq!(failed[0].current.herdr_status, None);
        assert_eq!(
            failed[0].current.revision.get(),
            2,
            "an unavailable poll does not create an attention opportunity"
        );
        assert_eq!(
            failed[0].current.availability,
            RuntimeObservationAvailability::Unobserved
        );
        assert_eq!(
            failed[0].current.last_observed_at, None,
            "failed Herdr polls cannot change hook observations"
        );
        assert_eq!(failed[0].current.last_observation_attempt_at, None);
        assert_eq!(failed[0].current.state_changed_at, None);
    }

    #[test]
    fn roster_removal_and_readdition_drop_all_ephemeral_runtime_state() {
        let durable = Arc::new(FakeDurableRoster::default());
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        durable
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let write_through = build_write_through_roster(durable).unwrap();
        let store = write_through.store();
        let mirror = write_through.mirror();
        let _ = mirror.apply_runtime_observations(
            &team,
            &[RosterRuntimeObservationUpdate::observed(
                agent.clone(),
                RuntimeMemberState::Active,
                RuntimeObservationSource::Heartbeat,
                IsoTimestamp::now(),
            )],
        );

        store
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: Vec::new(),
                refreshed_at: None,
            })
            .unwrap();
        store
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();

        assert_eq!(
            mirror.ephemeral_state(&team, &agent),
            Some(RosterMemberEphemeralState::default())
        );
    }

    #[test]
    fn set_ephemeral_state_is_a_no_op_for_an_absent_member() {
        let durable = Arc::new(FakeDurableRoster::default());
        let mirror = build_write_through_roster(durable).unwrap().mirror();
        let team = TeamName::from_validated(TEST_TEAM);
        let agent = AgentName::from_validated(TEST_AGENT);
        assert!(!mirror.set_herdr_wake_pending(&team, &agent, true));
    }

    #[test]
    fn reload_from_durable_re_derives_ram_and_drops_removed_teams() {
        let durable = Arc::new(FakeDurableRoster::default());
        let team = TeamName::from_validated(TEST_TEAM);
        durable
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![member(TEST_TEAM, TEST_AGENT)],
                refreshed_at: None,
            })
            .unwrap();
        let roster =
            build_write_through_roster(Arc::clone(&durable) as Arc<dyn RosterStore + Send + Sync>)
                .unwrap();
        let (store, mirror) = (roster.store(), roster.mirror());
        // Out-of-band durable mutation that bypasses the write-through seam.
        durable
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: Vec::new(),
                refreshed_at: None,
            })
            .unwrap();
        assert_eq!(
            mirror.load_team_roster(&team),
            vec![member(TEST_TEAM, TEST_AGENT)]
        );
        store.list_teams().unwrap(); // exercise through the RosterStore facade too
        mirror.reload_from_durable().unwrap();
        assert!(mirror.load_team_roster(&team).is_empty());
    }

    #[test]
    fn reload_from_durable_fails_closed_on_durable_error() {
        let durable = Arc::new(FakeDurableRoster::default());
        let mirror =
            build_write_through_roster(Arc::clone(&durable) as Arc<dyn RosterStore + Send + Sync>)
                .unwrap()
                .mirror();
        durable
            .fail_list_teams
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(mirror.reload_from_durable().is_err());
    }
}
