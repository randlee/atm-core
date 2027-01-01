use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use atm_storage::{
    AsyncGraftReceiverEndpointStore, AsyncMessageSearchStore,
    AsyncMessageStore as SharedAsyncMessageStore, AsyncTaskLedgerReader, GraftReceiverLease,
    MessageStore as SharedMessageStore, OwnerGeneration, PendingNudgeStore,
    RosterMemberEphemeralState, RosterRuntimeMirror, RosterRuntimeMutationOutcome,
    RosterRuntimeObservation, RosterRuntimeObservationUpdate, RosterStore as SharedRosterStore,
    TaskStore, TemplateCatalogStore, WriteThroughRosterStore,
};

use crate::boundary::{
    CronScheduleStore, CronTransitionStore, HookRegistrationStore, TemplateComposer,
};
use crate::config::AtmConfig;
use crate::delivery_policy::DeliveryRecipientSnapshot;
#[cfg(test)]
use crate::protocol::NotificationEvent;
#[cfg(any(test, feature = "test-utils"))]
use crate::read::seen_state;
use crate::schema::InboxMessage;
#[cfg(any(test, feature = "test-utils"))]
use crate::types::IsoTimestamp;
use crate::types::{AgentName, TeamName};
use sc_error::Error;

mod roster_resolution;
mod runtime_helpers;
mod unregistered;
mod workspace_config;
pub use runtime_helpers::{graft_store_error, with_default_local_service_runtime};
use unregistered::UnregisteredCounts;
use workspace_config::{WorkspaceConfigAccess, load_workspace_config};
const MAX_NON_CLAUDE_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Lease snapshots avoid a control-path SQLite lookup for every admitted
/// local message. A graft receiver refreshes every second, so retaining a
/// value for that same bounded interval preserves restart recovery: a missing
/// refresh expires the snapshot and the next delivery re-reads durable state.
const GRAFT_RECEIVER_LEASE_CACHE_TTL: Duration = Duration::from_secs(1);
pub(crate) const GRAFT_RECEIVER_LEASE_LOOKUP_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct CachedGraftReceiverLease {
    lease: Option<GraftReceiverLease>,
    expires_at: Instant,
}

#[derive(Default)]
struct GraftReceiverLeaseEntry {
    state: std::sync::Mutex<GraftReceiverLeaseState>,
    changed: std::sync::Condvar,
    #[cfg(test)]
    load_wait_observer: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    #[cfg(test)]
    invalidate_wait_observer: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

#[cfg(test)]
impl GraftReceiverLeaseEntry {
    fn signal_load_wait(&self) {
        if let Some(observer) = self
            .load_wait_observer
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = observer.send(());
        }
    }

    fn signal_invalidate_wait(&self) {
        if let Some(observer) = self
            .invalidate_wait_observer
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = observer.send(());
        }
    }
}

#[derive(Default)]
enum GraftReceiverLeaseState {
    #[default]
    Empty,
    Loading,
    Cached(CachedGraftReceiverLease),
}

struct GraftReceiverLeaseCache {
    entries: RwLock<BTreeMap<(TeamName, AgentName), Arc<GraftReceiverLeaseEntry>>>,
    ttl: Duration,
    #[cfg(test)]
    test_clock: std::sync::Mutex<Option<Instant>>,
}

impl Default for GraftReceiverLeaseCache {
    fn default() -> Self {
        Self {
            entries: RwLock::new(BTreeMap::new()),
            ttl: GRAFT_RECEIVER_LEASE_CACHE_TTL,
            #[cfg(test)]
            test_clock: std::sync::Mutex::new(None),
        }
    }
}

impl GraftReceiverLeaseCache {
    fn wait_for_in_flight_load<'entry>(
        entry: &'entry GraftReceiverLeaseEntry,
        mut state: MutexGuard<'entry, GraftReceiverLeaseState>,
        expires_at: Instant,
    ) -> Result<MutexGuard<'entry, GraftReceiverLeaseState>, Error> {
        while matches!(*state, GraftReceiverLeaseState::Loading) {
            #[cfg(test)]
            entry.signal_load_wait();
            let remaining = expires_at.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(atm_error::atm_daemon_unavailable_default(
                    "graft receiver lease lookup exceeded its deadline",
                ));
            }
            let (next_state, timeout) = entry
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next_state;
            if timeout.timed_out() && matches!(*state, GraftReceiverLeaseState::Loading) {
                return Err(atm_error::atm_daemon_unavailable_default(
                    "graft receiver lease lookup exceeded its deadline",
                ));
            }
        }
        Ok(state)
    }

    fn entry(&self, key: &(TeamName, AgentName)) -> Arc<GraftReceiverLeaseEntry> {
        {
            let entries = self
                .entries
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = entries.get(key) {
                return Arc::clone(entry);
            }
        }

        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            entries
                .entry(key.clone())
                .or_insert_with(|| Arc::new(GraftReceiverLeaseEntry::default())),
        )
    }

    fn invalidate(&self, team: &TeamName, agent: &AgentName) {
        let key = (team.clone(), agent.clone());
        let Some(entry) = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        else {
            return;
        };
        let mut state = entry
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Waiting for an in-flight durable lookup is deliberate: once a
        // receiver lifecycle mutation returns, it cannot be overwritten by
        // an older lookup that began before the mutation.
        while matches!(*state, GraftReceiverLeaseState::Loading) {
            #[cfg(test)]
            entry.signal_invalidate_wait();
            state = entry
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *state = GraftReceiverLeaseState::Empty;
    }

    fn load(
        &self,
        team: &TeamName,
        agent: &AgentName,
        deadline: Duration,
        load: impl FnOnce(Duration) -> Result<Option<GraftReceiverLease>, Error>,
    ) -> Result<Option<GraftReceiverLease>, Error> {
        let key = (team.clone(), agent.clone());
        let entry = self.entry(&key);
        let mut load = Some(load);
        let expires_at = Instant::now().checked_add(deadline).ok_or_else(|| {
            atm_error::atm_daemon_unavailable_default("graft receiver lease deadline overflow")
        })?;

        loop {
            let mut state = entry
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*state {
                GraftReceiverLeaseState::Cached(cached) if cached.expires_at > self.now() => {
                    return Ok(cached.lease.clone());
                }
                GraftReceiverLeaseState::Loading => {
                    drop(Self::wait_for_in_flight_load(&entry, state, expires_at)?);
                }
                GraftReceiverLeaseState::Cached(_) | GraftReceiverLeaseState::Empty => {
                    // Only this key's entry lock is held while loading. Other
                    // receivers remain free to perform their own durable
                    // lookup instead of being serialized behind a process-wide
                    // cache-map write guard.
                    *state = GraftReceiverLeaseState::Loading;
                    drop(state);
                    let remaining = expires_at.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(atm_error::atm_daemon_unavailable_default(
                            "graft receiver lease lookup exceeded its deadline",
                        ));
                    }
                    let result = load
                        .take()
                        .expect("each cache caller owns one durable lookup")(
                        remaining
                    );
                    let mut state = entry
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match &result {
                        Ok(lease) => {
                            *state = GraftReceiverLeaseState::Cached(CachedGraftReceiverLease {
                                lease: lease.clone(),
                                expires_at: self.now() + self.ttl,
                            });
                        }
                        Err(_) => *state = GraftReceiverLeaseState::Empty,
                    }
                    entry.changed.notify_all();
                    return result;
                }
            }
        }
    }

    #[cfg(test)]
    fn with_test_clock(ttl: Duration, now: Instant) -> Self {
        Self {
            entries: RwLock::new(BTreeMap::new()),
            ttl,
            test_clock: std::sync::Mutex::new(Some(now)),
        }
    }

    #[inline(always)]
    fn now(&self) -> Instant {
        #[cfg(test)]
        {
            self.test_clock
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .unwrap_or_else(Instant::now)
        }
        #[cfg(not(test))]
        {
            Instant::now()
        }
    }

    #[cfg(test)]
    fn set_test_clock(&self, now: Instant) {
        *self.test_clock.lock().unwrap_or_else(|p| p.into_inner()) = Some(now);
    }
}

pub(crate) trait RetainedServiceRuntime: crate::boundary::sealed::Sealed {
    fn harness_identity(
        &self,
        _team: &TeamName,
        _agent: &AgentName,
    ) -> Option<atm_storage::contract::HarnessIdentity> {
        None
    }
    fn load_config(&self, current_dir: &Path) -> Result<Option<AtmConfig>, Error>;
    fn load_nudge_template_override(
        &self,
        _team: &TeamName,
        _kind: crate::boundary::BuiltInNudgeTemplateKind,
    ) -> Result<Option<crate::boundary::TeamNudgeTemplateOverrideRow>, Error> {
        Ok(None)
    }
    fn graft_receiver_lease(
        &self,
        _team: &TeamName,
        _agent: &AgentName,
        _deadline: Duration,
    ) -> Result<Option<GraftReceiverLease>, Error> {
        Ok(None)
    }
    fn mark_graft_receiver_unreachable(
        &self,
        _team: &TeamName,
        _agent: &AgentName,
        _owner_generation: &OwnerGeneration,
        _now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn inbox_path(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
    ) -> Result<PathBuf, Error>;
    #[cfg(any(test, feature = "test-utils"))]
    fn load_seen_watermark(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
    ) -> Result<Option<IsoTimestamp>, Error>;
    #[cfg(any(test, feature = "test-utils"))]
    fn save_seen_watermark(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        timestamp: IsoTimestamp,
    ) -> Result<(), Error>;
    fn deliver_non_claude_payloads(
        &self,
        recipient: &DeliveryRecipientSnapshot,
        messages: &[InboxMessage],
    ) -> Result<(), Error>;
    fn load_roster_member(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Option<crate::boundary::RosterEntry>;
    fn load_team_roster(&self, team: &TeamName) -> Vec<crate::boundary::RosterEntry>;
    fn list_roster_teams(&self) -> Vec<TeamName> {
        Vec::new()
    }

    /// Validates a member token against the immutable roster and returns the
    /// canonical member that downstream code must use. Implementations that
    /// own the complete RAM mirror may also resolve an unqualified alias in
    /// another team.
    fn resolve_roster_member_at_ingress(
        &self,
        addressed_team: &TeamName,
        candidate: &AgentName,
        allow_database_wide_alias: bool,
    ) -> Option<(TeamName, AgentName)> {
        roster_resolution::resolve_retained_roster_member_at_ingress(
            self,
            addressed_team,
            candidate,
            allow_database_wide_alias,
        )
    }
}

fn required<T>(value: Option<T>, message: &str) -> Result<T, Error> {
    value.ok_or_else(|| atm_error::atm_daemon_unavailable_default(message))
}

#[derive(Clone)]
pub struct LocalServiceRuntime {
    pub(crate) message_store: std::sync::Arc<dyn SharedMessageStore + Send + Sync>,
    async_message_store: Option<std::sync::Arc<dyn SharedAsyncMessageStore + Send + Sync>>,
    async_mailbox_reader: Option<std::sync::Arc<dyn atm_storage::AsyncMailboxReader + Send + Sync>>,
    async_task_ledger_reader: Option<std::sync::Arc<dyn AsyncTaskLedgerReader + Send + Sync>>,
    async_message_search_store: Option<std::sync::Arc<dyn AsyncMessageSearchStore + Send + Sync>>,
    pub(crate) roster_store: std::sync::Arc<dyn SharedRosterStore + Send + Sync>,
    pub(crate) nudge_template_override_store:
        std::sync::Arc<dyn crate::boundary::NudgeTemplateOverrideStore + Send + Sync>,
    pub(crate) non_claude_outbound:
        std::sync::Arc<dyn crate::boundary::NonClaudeOutbound + Send + Sync>,
    /// Optional durable at-most-once delivery capability for deferred
    /// (`atm queue`) nudges. Unset in runtimes that never enqueue a deferred
    /// nudge, e.g. plain-text mailbox tests.
    pending_nudge_store: Option<std::sync::Arc<dyn PendingNudgeStore + Send + Sync>>,
    task_store: Option<std::sync::Arc<dyn TaskStore + Send + Sync>>,
    hook_registration_store: Option<Arc<dyn HookRegistrationStore>>,
    cron_schedule_store: Option<Arc<dyn CronScheduleStore>>,
    cron_transition_store: Option<Arc<dyn CronTransitionStore>>,
    graft_receiver_endpoint_store:
        Option<std::sync::Arc<dyn AsyncGraftReceiverEndpointStore + Send + Sync>>,
    /// Optional renderer selected by the bootstrap composition root. Core send
    /// policy sees only this port; it never depends on `sc-composer` itself.
    pub(crate) template_composer: Option<std::sync::Arc<dyn TemplateComposer>>,
    /// The sealed storage capability for the one atomic
    /// template-registration-plus-decomposed-message operation.
    pub(crate) template_catalog_store:
        Option<std::sync::Arc<dyn TemplateCatalogStore + Send + Sync>>,
    /// The runtime-owned, write-through RAM roster mirror used by every
    /// roster consumer (admission, send/recipient resolution, Herdr
    /// queue-wake, doctor/diagnostics, graft). Built and hydrated once by
    /// the storage composition root (`atm-storage-rusqlite`'s
    /// `roster_runtime::build_write_through_roster`, boundary
    /// `BOUNDARY-RosterStore-Sqlite-WriteThrough`) before this runtime is
    /// constructed; every subsequent durable roster write updates it in the
    /// same operation. No consumer reads durable roster state on a
    /// per-request or per-tick path.
    roster_runtime: Arc<dyn RosterRuntimeMirror + Send + Sync>,
    /// Short-lived receiver endpoint snapshots keep the graft registry's
    /// control-path SQLite lookup out of the local write hot path.
    graft_receiver_lease_cache: Arc<GraftReceiverLeaseCache>,
    session_registration: Arc<std::sync::Mutex<UnregisteredCounts>>,
    workspace_config_access: WorkspaceConfigAccess,
}

impl LocalServiceRuntime {
    /// Loads the team override for a built-in nudge template.
    pub fn load_nudge_template_override(
        &self,
        team: &TeamName,
        kind: crate::boundary::BuiltInNudgeTemplateKind,
    ) -> Result<Option<crate::boundary::TeamNudgeTemplateOverrideRow>, Error> {
        self.nudge_template_override_store
            .load_template_override(team, kind)
    }

    /// Resolves the current direct transport for a committed cron lifecycle
    /// prompt using the same roster and lease policy as message delivery.
    pub fn resolve_cron_lifecycle_nudge_target(
        &self,
        team: &TeamName,
        recipient: &AgentName,
        rendered_nudge: String,
    ) -> Result<
        Option<(
            crate::boundary::CronLifecycleNudgeTarget,
            Option<crate::boundary::DirectSessionTarget>,
        )>,
        Error,
    > {
        use crate::boundary::{
            CronLifecycleNudgeTarget as Target, GraftNudgeTarget, HerdrNudgeTarget,
            LocalTmuxNudgeTarget,
        };

        let snapshot = crate::delivery_policy::DeliveryPolicyCoordinator::new()
            .resolve_recipient_snapshot(self, team, recipient)?;
        let fallback = if snapshot.local_tmux_post_send {
            snapshot.recipient_pane_id.map(|pane_id| {
                Target::Tmux(LocalTmuxNudgeTarget {
                    pane_id,
                    rendered_nudge,
                })
            })
        } else if snapshot.local_herdr_post_send {
            crate::delivery_channel::resolve_herdr_agent_target(
                recipient,
                snapshot.herdr_agent,
                "cron_lifecycle_herdr_dispatch",
            )
            .map(|agent| {
                Target::Herdr(HerdrNudgeTarget {
                    agent,
                    session: snapshot.herdr_session,
                    rendered_nudge,
                })
            })
        } else if snapshot.graft_post_send {
            Some(Target::Graft(GraftNudgeTarget {
                recipient: recipient.clone(),
                recipient_team: team.clone(),
                rendered_nudge,
            }))
        } else {
            None
        };
        let target = fallback.or_else(|| snapshot.direct.as_ref().map(|_| Target::Unconfigured));
        Ok(target.map(|target| (target, snapshot.direct)))
    }

    ///
    /// `roster` is the indivisible paired handle returned by the storage
    /// composition root's write-through roster factory. Hydration already
    /// happened, fail-closed, before this constructor receives it; callers
    /// cannot pair an unrelated durable store and RAM mirror.
    pub fn new_with_delivery_boundaries(
        message_store: std::sync::Arc<dyn SharedMessageStore + Send + Sync>,
        roster: WriteThroughRosterStore,
        nudge_template_override_store: std::sync::Arc<
            dyn crate::boundary::NudgeTemplateOverrideStore + Send + Sync,
        >,
        non_claude_outbound: std::sync::Arc<dyn crate::boundary::NonClaudeOutbound + Send + Sync>,
    ) -> Self {
        Self {
            message_store,
            async_message_store: None,
            async_mailbox_reader: None,
            async_task_ledger_reader: None,
            async_message_search_store: None,
            roster_store: roster.store(),
            nudge_template_override_store,
            non_claude_outbound,
            pending_nudge_store: None,
            task_store: None,
            hook_registration_store: None,
            cron_schedule_store: None,
            cron_transition_store: None,
            graft_receiver_endpoint_store: None,
            template_composer: None,
            template_catalog_store: None,
            roster_runtime: roster.mirror(),
            graft_receiver_lease_cache: Arc::new(GraftReceiverLeaseCache::default()),
            session_registration: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            workspace_config_access: WorkspaceConfigAccess::Client,
        }
    }

    /// Installs the storage catalog and the composition-root renderer port
    /// used by render-on-read. The core remains independent of the concrete
    /// adapter; tests may leave this seam unset for plain-text mailboxes.
    #[must_use]
    pub fn with_template_rendering(
        mut self,
        template_catalog_store: std::sync::Arc<dyn TemplateCatalogStore + Send + Sync>,
        template_composer: Option<std::sync::Arc<dyn crate::boundary::TemplateComposer>>,
    ) -> Self {
        self.template_catalog_store = Some(template_catalog_store);
        self.template_composer = template_composer;
        self
    }

    /// Attaches the Tokio-safe durable-admission boundary selected by the
    /// composition root. The legacy synchronous store remains available only
    /// to transitional non-Tokio callers.
    #[must_use]
    pub fn with_async_message_store(
        mut self,
        async_message_store: std::sync::Arc<dyn SharedAsyncMessageStore + Send + Sync>,
    ) -> Self {
        self.async_message_store = Some(async_message_store);
        self
    }

    /// Attaches the bounded read-only mailbox capability selected by the
    /// storage composition root.  It is deliberately separate from the
    /// ordered durable writer lane.
    #[must_use]
    pub fn with_async_mailbox_reader(
        mut self,
        async_mailbox_reader: std::sync::Arc<dyn atm_storage::AsyncMailboxReader + Send + Sync>,
    ) -> Self {
        self.async_mailbox_reader = Some(async_mailbox_reader);
        self
    }

    /// Returns the Tokio-safe bounded mailbox reader selected by composition.
    pub fn async_mailbox_reader(
        &self,
    ) -> Result<std::sync::Arc<dyn atm_storage::AsyncMailboxReader + Send + Sync>, Error> {
        required(
            self.async_mailbox_reader.clone(),
            "Tokio mailbox reader was not installed in this runtime",
        )
    }

    /// Attaches the bounded read-only task-ledger capability selected by the
    /// storage composition root.
    #[must_use]
    pub fn with_async_task_ledger_reader(
        mut self,
        reader: std::sync::Arc<dyn AsyncTaskLedgerReader + Send + Sync>,
    ) -> Self {
        self.async_task_ledger_reader = Some(reader);
        self
    }

    /// Returns the runtime-selected bounded task-ledger reader.
    pub fn async_task_ledger_reader(
        &self,
    ) -> Result<std::sync::Arc<dyn AsyncTaskLedgerReader + Send + Sync>, Error> {
        required(
            self.async_task_ledger_reader.clone(),
            "Tokio task-ledger reader was not installed in this runtime",
        )
    }

    /// Attaches the Tokio-safe typed search capability selected by the one
    /// storage composition root.  HTTP awaits this port directly; it never
    /// opens a synchronous SQLite reader on a request worker.
    #[must_use]
    pub fn with_async_message_search_store(
        mut self,
        async_message_search_store: std::sync::Arc<dyn AsyncMessageSearchStore + Send + Sync>,
    ) -> Self {
        self.async_message_search_store = Some(async_message_search_store);
        self
    }

    /// Returns the runtime-selected typed asynchronous search capability.
    pub fn async_message_search_store(
        &self,
    ) -> Result<std::sync::Arc<dyn AsyncMessageSearchStore + Send + Sync>, Error> {
        required(
            self.async_message_search_store.clone(),
            "Tokio typed message search was not installed in this runtime",
        )
    }

    /// Attaches the durable at-most-once delivery capability for deferred
    /// (`atm queue`) nudges selected by the composition root.
    #[must_use]
    pub fn with_pending_nudge_store(
        mut self,
        pending_nudge_store: std::sync::Arc<dyn PendingNudgeStore + Send + Sync>,
    ) -> Self {
        self.pending_nudge_store = Some(pending_nudge_store);
        self
    }

    /// Returns the runtime-selected deferred-nudge delivery capability.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if no `PendingNudgeStore` was installed in this
    /// runtime.
    pub fn pending_nudge_store(
        &self,
    ) -> Result<std::sync::Arc<dyn PendingNudgeStore + Send + Sync>, Error> {
        required(
            self.pending_nudge_store.clone(),
            "the deferred-nudge pending store was not installed in this runtime",
        )
    }

    /// Attaches the durable task-ledger capability selected by composition.
    #[must_use]
    pub fn with_task_store(
        mut self,
        task_store: std::sync::Arc<dyn TaskStore + Send + Sync>,
    ) -> Self {
        self.task_store = Some(task_store);
        self
    }

    /// Returns the runtime-selected task ledger capability.
    pub fn task_store(&self) -> Result<std::sync::Arc<dyn TaskStore + Send + Sync>, Error> {
        required(
            self.task_store.clone(),
            "the task store was not installed in this runtime",
        )
    }

    #[must_use]
    pub fn with_hook_registration_store(mut self, store: Arc<dyn HookRegistrationStore>) -> Self {
        self.hook_registration_store = Some(store);
        self
    }

    pub fn hook_registration_store(&self) -> Result<Arc<dyn HookRegistrationStore>, Error> {
        required(
            self.hook_registration_store.clone(),
            "the hook registration store was not installed in this runtime",
        )
    }

    #[must_use]
    pub fn with_cron_schedule_store(mut self, store: Arc<dyn CronScheduleStore>) -> Self {
        self.cron_schedule_store = Some(store);
        self
    }

    pub fn cron_schedule_store(&self) -> Result<Arc<dyn CronScheduleStore>, Error> {
        required(
            self.cron_schedule_store.clone(),
            "the cron schedule store was not installed in this runtime",
        )
    }

    #[must_use]
    pub fn with_cron_transition_store(mut self, store: Arc<dyn CronTransitionStore>) -> Self {
        self.cron_transition_store = Some(store);
        self
    }

    pub fn cron_transition_store(&self) -> Result<Arc<dyn CronTransitionStore>, Error> {
        required(
            self.cron_transition_store.clone(),
            "the cron transition store was not installed in this runtime",
        )
    }

    /// Attaches the durable graft receiver endpoint registry for local-only
    /// registration, refresh, unregistration, and lookup requests.
    #[must_use]
    pub fn with_graft_receiver_endpoint_store(
        mut self,
        store: std::sync::Arc<dyn AsyncGraftReceiverEndpointStore + Send + Sync>,
    ) -> Self {
        self.graft_receiver_endpoint_store = Some(store);
        self
    }

    pub fn graft_receiver_endpoint_store(
        &self,
    ) -> Result<std::sync::Arc<dyn AsyncGraftReceiverEndpointStore + Send + Sync>, Error> {
        required(
            self.graft_receiver_endpoint_store.clone(),
            "the graft receiver endpoint store was not installed in this runtime",
        )
    }

    /// Invalidates a receiver's admission snapshot after a durable lease
    /// mutation. Registration, refresh, unregistration, and delivery failure
    /// all call this so a stale endpoint cannot outlive a receiver restart.
    pub fn invalidate_graft_receiver_lease(&self, team: &TeamName, agent: &AgentName) {
        self.graft_receiver_lease_cache.invalidate(team, agent);
    }

    /// Attaches the approved template renderer port at the composition root.
    #[must_use]
    pub fn with_template_composer(
        mut self,
        template_composer: std::sync::Arc<dyn TemplateComposer>,
    ) -> Self {
        self.template_composer = Some(template_composer);
        self
    }

    /// Returns the bootstrap-installed renderer, if this runtime supports
    /// template-aware sends.
    #[must_use]
    pub fn template_composer(&self) -> Option<std::sync::Arc<dyn TemplateComposer>> {
        self.template_composer.clone()
    }

    /// Returns the bootstrap-installed catalog capability, if this runtime
    /// supports decomposed template admission.
    #[must_use]
    pub fn template_catalog_store(
        &self,
    ) -> Option<std::sync::Arc<dyn TemplateCatalogStore + Send + Sync>> {
        self.template_catalog_store.clone()
    }

    /// Awaits bounded admission and the durable outcome without blocking a
    /// Tokio request executor. This is the replacement daemon's write seam.
    pub async fn save_message_if_absent_async(
        &self,
        message: crate::boundary::Message,
    ) -> Result<Option<crate::boundary::Message>, Error> {
        let store = required(
            self.async_message_store.as_ref(),
            "Tokio durable message admission was not installed in this runtime",
        )?;
        store.save_message_if_absent_async(message).await
    }

    /// Awaits one provenance-aware admission and preserves any task-close
    /// outcome produced by the ordered writer transaction.
    pub async fn admit_message_with_provenance_async(
        &self,
        message: crate::boundary::Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error> {
        let store = required(
            self.async_message_store.as_ref(),
            "Tokio durable message admission was not installed in this runtime",
        )?;
        store
            .admit_message_with_provenance_async(message, provenance)
            .await
    }

    /// One durable Tokio admission for a decomposed template message.
    pub async fn admit_template_message_async(
        &self,
        admission: atm_storage::TemplateMessageAdmission,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error> {
        let store = required(
            self.async_message_store.as_ref(),
            "Tokio template message admission was not installed in this runtime",
        )?;
        store.admit_template_message_async(admission).await
    }

    /// Loads a threaded-message validation projection through the bounded
    /// Tokio reader lane. It never enters the ordered writer queue.
    pub async fn list_messages_async(
        &self,
        query: atm_storage::MessageQuery,
    ) -> Result<Vec<crate::boundary::Message>, Error> {
        let scope = atm_storage::MailboxScope::new(query.team.clone(), query.agent.clone());
        let deadline = atm_storage::ReadDeadline::new(std::time::Duration::from_secs(5))?;
        self.async_mailbox_reader()?
            .list_messages(scope, query, deadline)
            .await
            .map_err(|error| atm_error::atm_daemon_unavailable_default(error.to_string()))
    }

    /// Performs the acknowledgement source transition and reply insertion on
    /// the same async durable-admission lane as ordinary writes.
    pub async fn acknowledge_message_atomically_async(
        &self,
        source: atm_storage::AcknowledgementSource,
        builder: std::sync::Arc<dyn atm_storage::AcknowledgementReplyBuilder>,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::AcknowledgementCommit>, Error> {
        let store = required(
            self.async_message_store.as_ref(),
            "Tokio acknowledgement admission was not installed in this runtime",
        )?;
        store
            .acknowledge_message_atomically_async(source, builder)
            .await
    }

    /// Performs a generation-fenced acknowledgement source transition and
    /// reply insertion on the same ordered writer transaction.
    pub async fn acknowledge_message_atomically_with_origin_async(
        &self,
        source: atm_storage::AcknowledgementSource,
        builder: std::sync::Arc<dyn atm_storage::AcknowledgementReplyBuilder>,
        origin: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::AcknowledgementCommit>, Error> {
        let store = required(
            self.async_message_store.as_ref(),
            "Tokio acknowledgement admission was not installed in this runtime",
        )?;
        store
            .acknowledge_message_atomically_with_origin_async(source, builder, origin)
            .await
    }

    /// Returns the daemon-owned runtime view. A system daemon must not read a
    /// caller-supplied workspace path while handling an IPC or peer request.
    pub fn without_workspace_config(mut self) -> Self {
        self.workspace_config_access = WorkspaceConfigAccess::Disabled;
        self
    }

    /// Reads one member's ephemeral (non-durable) roster state from RAM.
    /// Returns `None` when the member is not present in the current roster
    /// snapshot.
    pub fn roster_ephemeral_state(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Option<RosterMemberEphemeralState> {
        self.roster_runtime.ephemeral_state(team, agent)
    }

    pub fn session_owner(
        &self,
        session_id: &crate::types::SessionId,
        allow_unconfirmed_app: bool,
    ) -> Result<crate::protocol::SessionResolveResponse, Error> {
        let mut found: Option<crate::protocol::SessionResolveResponse> = None;
        for team in self.roster_runtime.list_teams() {
            for row in self.roster_runtime.load_team_roster(&team) {
                let binding_matches = allow_unconfirmed_app
                    && row
                        .harness_session
                        .is_some_and(|binding| &binding.session_id == session_id);
                let live_matches = self
                    .roster_ephemeral_state(&team, &row.agent_name)
                    .is_some_and(|state| {
                        state.runtime.harness_sessions.sessions.iter().any(|entry| {
                            &entry.session_id == session_id
                                && entry.session_state == crate::protocol::SessionState::Running
                                && (entry.launch == crate::protocol::LaunchKind::App
                                    || crate::process::harness_process_status(entry)
                                        != atm_storage::contract::HarnessProcessStatus::Gone)
                        })
                    });
                if binding_matches || live_matches {
                    if let Some(previous) = found {
                        return Err(atm_error::atm_identity_conflict(format!(
                            "session is registered to {}@{} and {}@{}",
                            previous.member, previous.team, row.agent_name, team
                        )));
                    }
                    found = Some(crate::protocol::SessionResolveResponse {
                        team: team.clone(),
                        member: row.agent_name,
                    });
                }
            }
        }
        found.ok_or_else(atm_error::atm_identity_unavailable)
    }

    pub fn verify_session_owner(
        &self,
        session_id: &crate::types::SessionId,
        team: &TeamName,
        member: &AgentName,
    ) -> Result<(), Error> {
        match self.session_owner(session_id, true) {
            Ok(owner) if &owner.team != team || &owner.member != member => {
                Err(atm_error::atm_identity_conflict(format!(
                    "{member}@{team} supplied a session registered to {}@{}",
                    owner.member, owner.team
                )))
            }
            Err(error) if !error.is(atm_error::ATM_IDENTITY_UNAVAILABLE) => Err(error),
            _ => Ok(()),
        }
    }

    pub fn register_harness_session(
        &self,
        team: &TeamName,
        member: &AgentName,
        report: atm_storage::contract::HarnessIdentity,
    ) -> Result<(bool, bool), Error> {
        let mut writer = self
            .session_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.verify_session_owner(&report.session_id, team, member)?;
        if report.launch == crate::protocol::LaunchKind::App {
            let binding = atm_storage::contract::AppSessionBinding {
                harness: report.harness,
                session_id: report.session_id.clone(),
            };
            if !self
                .roster_store
                .set_app_session_binding(team, member, Some(binding))?
            {
                return Ok((false, false));
            }
        }
        let session_id = report.session_id.clone();
        let result = self.report_harness_session(team, member, report);
        if result.is_some() {
            writer.remove(&session_id);
        }
        Ok((result == Some(false), result == Some(true)))
    }

    /// Records one authenticated hook observation in the canonical runtime mirror.
    pub fn report_harness_session(
        &self,
        team: &TeamName,
        member: &AgentName,
        mut report: atm_storage::contract::HarnessIdentity,
    ) -> Option<bool> {
        if let Some(process) = report.pid.and_then(crate::process::process_identity) {
            report.process_started_at = Some(process.started_at);
            report.process_name = Some(process.name);
        }
        self.roster_runtime.report_harness_session(
            team,
            member,
            report,
            &mut crate::process::harness_process_status,
        )
    }

    /// Runs a terminal escalation admission while holding the source member's
    /// roster read guard. Accepted roster observations take the paired write
    /// guard, preventing a kind or epoch transition from racing the durable
    /// terminal-marker write.
    pub(crate) fn with_roster_member_runtime_admission<T>(
        &self,
        team: &TeamName,
        agent: &AgentName,
        operation: impl FnOnce(Option<RosterMemberEphemeralState>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut operation = Some(operation);
        let mut outcome = None;
        self.roster_runtime
            .with_member_runtime_admission(team, agent, &mut |state| {
                outcome = Some(operation
                    .take()
                    .expect("roster admission operation runs exactly once")(
                    state
                ));
                Ok(())
            })?;
        outcome.expect("roster admission operation must run")
    }

    /// Applies a batch of accepted runtime observations to the canonical
    /// ephemeral master-roster record. Missing members produce no outcome.
    pub fn apply_roster_runtime_observations(
        &self,
        team: &TeamName,
        updates: &[RosterRuntimeObservationUpdate],
    ) -> Vec<RosterRuntimeMutationOutcome> {
        self.roster_runtime
            .apply_runtime_observations(team, updates)
    }

    /// Reads one team's canonical runtime observations in roster order.
    pub fn roster_runtime_observations(
        &self,
        team: &TeamName,
    ) -> Vec<(AgentName, RosterRuntimeObservation)> {
        self.roster_runtime.load_runtime_observations(team)
    }

    /// Sets one member's Herdr wake-pending ephemeral flag in RAM only.
    /// Returns `false` without effect when the member is not present in the
    /// current roster snapshot.
    pub fn set_roster_herdr_wake_pending(
        &self,
        team: &TeamName,
        agent: &AgentName,
        pending: bool,
    ) -> bool {
        self.roster_runtime
            .set_herdr_wake_pending(team, agent, pending)
    }

    /// Re-hydrates the RAM roster mirror from the durable roster store.
    ///
    /// This is *not* the write-through synchronization mechanism -- every
    /// durable roster write already updates RAM in the same operation. This
    /// method exists only for the authenticated control-plane reload
    /// boundary, which may want to re-derive RAM from durable state (e.g.
    /// after an out-of-band durable migration); it is never required for
    /// correctness of the normal mutation path.
    ///
    /// # Errors
    /// Fails closed: a durable read failure leaves the RAM mirror as it was
    /// before the reload was attempted (the mirror itself clears and
    /// re-hydrates atomically per the implementation's own contract), and
    /// the error is propagated to the caller rather than silently degrading.
    pub fn reload_roster_from_durable_store(&self) -> Result<(), Error> {
        self.roster_runtime.reload_from_durable()
    }

    /// Returns the single write-through roster seam used by every roster
    /// consumer.
    ///
    /// Reads served through this handle come from the RAM roster mirror,
    /// never SQLite. A write performed through this handle durably persists
    /// first, then updates the RAM mirror in the same operation. The only
    /// SQLite roster reads outside of this handle happen once, at
    /// construction (before this runtime exists) or at an explicit
    /// [`LocalServiceRuntime::reload_roster_from_durable_store`] call.
    #[doc(hidden)]
    pub fn shared_roster_store_arc(&self) -> std::sync::Arc<dyn SharedRosterStore + Send + Sync> {
        std::sync::Arc::clone(&self.roster_store)
    }
}

impl fmt::Debug for LocalServiceRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalServiceRuntime")
            .field(
                "message_store",
                &std::sync::Arc::as_ptr(&self.message_store),
            )
            .field("async_message_store", &self.async_message_store.is_some())
            .field(
                "async_task_ledger_reader",
                &self.async_task_ledger_reader.is_some(),
            )
            .field("roster_store", &std::sync::Arc::as_ptr(&self.roster_store))
            .field(
                "nudge_template_override_store",
                &std::sync::Arc::as_ptr(&self.nudge_template_override_store),
            )
            .field(
                "non_claude_outbound",
                &std::sync::Arc::as_ptr(&self.non_claude_outbound),
            )
            .field("pending_nudge_store", &self.pending_nudge_store.is_some())
            .field(
                "graft_receiver_endpoint_store",
                &self.graft_receiver_endpoint_store.is_some(),
            )
            .finish()
    }
}

impl crate::boundary::sealed::Sealed for LocalServiceRuntime {}

#[derive(Clone)]
/// Production fallback boundary used when the daemon runtime is not composing
/// a dedicated non-Claude outbound adapter. This is not a test double.
pub struct LocalFileNonClaudeOutbound {
    output_path: Option<PathBuf>,
}

impl LocalFileNonClaudeOutbound {
    pub fn new() -> Self {
        Self { output_path: None }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test_with_path(path: PathBuf) -> Self {
        Self {
            output_path: Some(path),
        }
    }
}

impl Default for LocalFileNonClaudeOutbound {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for LocalFileNonClaudeOutbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalFileNonClaudeOutbound(..)")
    }
}

impl crate::boundary::sealed::Sealed for LocalFileNonClaudeOutbound {}

impl crate::boundary::NonClaudeOutbound for LocalFileNonClaudeOutbound {
    fn deliver_payloads(
        &self,
        request: crate::boundary::NonClaudeOutboundDeliveryRequest,
    ) -> Result<crate::boundary::NonClaudeOutboundDeliveryResponse, Error> {
        let output_path = match &self.output_path {
            Some(path) => path.clone(),
            None => crate::home::host_runtime_dir()?.join("non_claude_outbound.jsonl"),
        };
        let bytes = serde_json::to_vec(&request).map_err(atm_error::json_error)?;
        if bytes.len() > MAX_NON_CLAUDE_PAYLOAD_BYTES {
            return Err(atm_error::atm_mailbox_write_failed(format!(
                "non-Claude outbound payload for {} exceeded {MAX_NON_CLAUDE_PAYLOAD_BYTES} bytes",
                output_path.display()
            )));
        }
        let parent = output_path.parent().ok_or_else(|| {
            atm_error::atm_mailbox_write_failed(format!(
                "non-Claude outbound path {} has no parent directory",
                output_path.display()
            ))
        })?;
        std::fs::create_dir_all(parent).map_err(|error| {
            atm_error::atm_mailbox_write_failed(format!(
                "failed to create non-Claude outbound directory {}: {error}",
                parent.display()
            ))
        })?;
        crate::mailbox::atomic::append_jsonl_record(&output_path, &request)?;
        Ok(crate::boundary::NonClaudeOutboundDeliveryResponse {
            delivered_messages: request.messages.len(),
        })
    }
}

#[cfg(test)]
pub(crate) fn append_notification_log_at_path(
    path: &Path,
    event: &NotificationEvent,
) -> Result<(), Error> {
    let parent = path.parent().ok_or_else(|| {
        atm_error::atm_mailbox_write_failed(format!(
            "notification log path {} has no parent directory",
            path.display()
        ))
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        atm_error::atm_mailbox_write_failed(format!(
            "failed to create notification log directory {}: {error}",
            parent.display()
        ))
    })?;
    crate::mailbox::atomic::append_jsonl_record(path, event)
}

impl RetainedServiceRuntime for LocalServiceRuntime {
    fn harness_identity(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Option<atm_storage::contract::HarnessIdentity> {
        self.roster_ephemeral_state(team, agent)?
            .runtime
            .harness_sessions
            .primary()
            .cloned()
    }
    fn load_config(&self, current_dir: &Path) -> Result<Option<AtmConfig>, Error> {
        load_workspace_config(self.workspace_config_access, current_dir)
    }

    fn load_nudge_template_override(
        &self,
        team: &TeamName,
        kind: crate::boundary::BuiltInNudgeTemplateKind,
    ) -> Result<Option<crate::boundary::TeamNudgeTemplateOverrideRow>, Error> {
        self.nudge_template_override_store
            .load_template_override(team, kind)
    }

    fn graft_receiver_lease(
        &self,
        team: &TeamName,
        agent: &AgentName,
        deadline: Duration,
    ) -> Result<Option<GraftReceiverLease>, Error> {
        let Some(store) = &self.graft_receiver_endpoint_store else {
            return Ok(None);
        };
        self.graft_receiver_lease_cache
            .load(team, agent, deadline, |remaining| {
                store
                    .lookup_with_deadline(team, agent, remaining)
                    .map_err(graft_store_error)
            })
    }

    fn mark_graft_receiver_unreachable(
        &self,
        team: &TeamName,
        agent: &AgentName,
        owner_generation: &OwnerGeneration,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Error> {
        let Some(store) = &self.graft_receiver_endpoint_store else {
            return Ok(());
        };
        store
            .mark_unreachable(team, agent, owner_generation, now)
            .map_err(graft_store_error)?;
        self.invalidate_graft_receiver_lease(team, agent);
        Ok(())
    }

    fn inbox_path(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
    ) -> Result<PathBuf, Error> {
        crate::home::inbox_path_from_home(home_dir, team, agent)
    }

    #[cfg(any(test, feature = "test-utils"))]
    fn load_seen_watermark(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
    ) -> Result<Option<IsoTimestamp>, Error> {
        seen_state::load_seen_watermark(home_dir, team, agent)
    }

    #[cfg(any(test, feature = "test-utils"))]
    fn save_seen_watermark(
        &self,
        home_dir: &Path,
        team: &TeamName,
        agent: &AgentName,
        timestamp: IsoTimestamp,
    ) -> Result<(), Error> {
        seen_state::save_seen_watermark(home_dir, team, agent, timestamp)
    }

    fn load_roster_member(
        &self,
        team: &TeamName,
        agent: &AgentName,
    ) -> Option<crate::boundary::RosterEntry> {
        self.roster_runtime.load_roster_member(team, agent)
    }

    fn load_team_roster(&self, team: &TeamName) -> Vec<crate::boundary::RosterEntry> {
        self.roster_runtime.load_team_roster(team)
    }

    fn list_roster_teams(&self) -> Vec<TeamName> {
        self.roster_runtime.list_teams()
    }

    fn deliver_non_claude_payloads(
        &self,
        recipient: &DeliveryRecipientSnapshot,
        messages: &[InboxMessage],
    ) -> Result<(), Error> {
        self.non_claude_outbound
            .deliver_payloads(crate::boundary::NonClaudeOutboundDeliveryRequest {
                team: recipient.team.clone(),
                agent: recipient.agent.clone(),
                recipient_pane_id: recipient.recipient_pane_id.clone(),
                messages: messages.to_vec(),
            })
            .map(|_| ())
    }
}

#[cfg(test)]
mod workspace_config_tests {
    use super::{WorkspaceConfigAccess, load_workspace_config};

    #[test]
    fn disabled_runtime_never_reads_a_callers_workspace_config() {
        let workspace = tempfile::tempdir().expect("workspace");
        std::fs::write(workspace.path().join(".atm.toml"), "not valid toml = [")
            .expect("fixture config");

        let config = load_workspace_config(WorkspaceConfigAccess::Disabled, workspace.path())
            .expect("daemon config access is disabled");

        assert!(config.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GraftReceiverLeaseCache, LocalFileNonClaudeOutbound, MAX_NON_CLAUDE_PAYLOAD_BYTES,
        append_notification_log_at_path,
    };

    use crate::protocol::{NotificationEvent, NotificationKind};
    use crate::schema::InboxMessage;
    use crate::types::{AgentName, IsoTimestamp, TeamName};
    use chrono::Utc;
    use sc_error::Error;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::test_support::HANG_GUARD as WAIT_CEILING;
    use tempfile::tempdir;

    struct UnusedRuntimeStore;

    impl atm_storage::contract::sealed::Sealed for UnusedRuntimeStore {}

    impl atm_storage::MessageStore for UnusedRuntimeStore {
        fn save_message(&self, _message: &atm_storage::Message) -> Result<(), Error> {
            unreachable!("task-store absence test does not write messages")
        }

        fn admit_message_with_provenance(
            &self,
            _message: &atm_storage::Message,
            _provenance: atm_storage::MessageWriteOrigin,
        ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, Error>
        {
            unreachable!("task-store absence test does not admit messages")
        }

        fn save_messages_atomically(
            &self,
            _messages: &[atm_storage::Message],
        ) -> Result<(), Error> {
            unreachable!("task-store absence test does not write messages")
        }

        fn load_message(
            &self,
            _key: &atm_storage::MessageKey,
        ) -> Result<Option<atm_storage::Message>, Error> {
            unreachable!("task-store absence test does not read messages")
        }

        fn list_messages(
            &self,
            _query: &atm_storage::MessageQuery,
        ) -> Result<Vec<atm_storage::Message>, Error> {
            unreachable!("task-store absence test does not list messages")
        }

        fn delete_message(&self, _key: &atm_storage::MessageKey) -> Result<(), Error> {
            unreachable!("task-store absence test does not delete messages")
        }
    }

    impl atm_storage::RosterStore for UnusedRuntimeStore {
        fn load_roster(&self, _team: &TeamName) -> Result<atm_storage::RosterSnapshot, Error> {
            unreachable!("task-store absence test does not read rosters")
        }

        fn save_roster(
            &self,
            _roster: &atm_storage::RosterSnapshot,
        ) -> Result<atm_storage::contract::StoredAppSessionBindings, Error> {
            unreachable!("task-store absence test does not write rosters")
        }

        fn set_app_session_binding(
            &self,
            _team: &atm_storage::TeamName,
            _member: &atm_storage::AgentName,
            _registration: Option<atm_storage::contract::AppSessionBinding>,
        ) -> Result<bool, Error> {
            Ok(false)
        }

        fn list_teams(&self) -> Result<Vec<TeamName>, Error> {
            Ok(Vec::new())
        }
    }

    impl crate::boundary::NudgeTemplateOverrideStore for UnusedRuntimeStore {
        fn list_stale_template_override_kinds(
            &self,
            _team: &TeamName,
        ) -> Result<Vec<crate::boundary::StaleNudgeTemplateOverrideKind>, Error> {
            Ok(Vec::new())
        }

        fn list_template_overrides(
            &self,
            _team: &TeamName,
        ) -> Result<Vec<crate::boundary::TeamNudgeTemplateOverrideRow>, Error> {
            Ok(Vec::new())
        }

        fn load_template_override(
            &self,
            _team: &TeamName,
            _kind: crate::boundary::BuiltInNudgeTemplateKind,
        ) -> Result<Option<crate::boundary::TeamNudgeTemplateOverrideRow>, Error> {
            unreachable!("task-store absence test does not read nudge templates")
        }

        fn save_template_override(
            &self,
            _team: &TeamName,
            _kind: crate::boundary::BuiltInNudgeTemplateKind,
            _template_body: &str,
        ) -> Result<crate::boundary::TeamNudgeTemplateOverrideRow, Error> {
            unreachable!("task-store absence test does not write nudge templates")
        }

        fn disable_template_override(
            &self,
            _team: &TeamName,
            _kind: crate::boundary::BuiltInNudgeTemplateKind,
        ) -> Result<crate::boundary::TeamNudgeTemplateOverrideRow, Error> {
            unreachable!("task-store absence test does not write nudge templates")
        }

        fn clear_template_override(&self, _team: &TeamName, _kind: &str) -> Result<bool, Error> {
            unreachable!("task-store absence test does not write nudge templates")
        }
    }

    fn message() -> InboxMessage {
        InboxMessage {
            from: "sender".parse::<AgentName>().expect("sender"),
            source_chat_id: None,
            text: "hello".to_string(),
            timestamp: IsoTimestamp::from_datetime(Utc::now()),
            read: false,
            source_team: Some("test-team".parse::<TeamName>().expect("team")),
            destination_chat_id: None,
            summary: None,
            message_id: None,
            requires_ack: false,
            pending_ack_at: None,
            acknowledged_at: None,
            acknowledges_message_id: None,
            parent_message_id: None,
            thread_mode: None,
            expires_at: None,
            task_id: None,
            placement: None,
            task_op: None,
            task_complete: None,
            extra: serde_json::Map::new(),
        }
    }

    fn read_notification_events(path: &std::path::Path) -> Vec<NotificationEvent> {
        std::fs::read_to_string(path)
            .expect("notifications")
            .lines()
            .map(|line| serde_json::from_str(line).expect("notification event"))
            .collect()
    }

    #[test]
    fn notification_logging_appends_directly_at_event_site() {
        let tempdir = tempdir().expect("tempdir");
        let notification_path = tempdir.path().join("notifications.jsonl");
        let event = NotificationEvent {
            kind: NotificationKind::Delivery,
            detail: "runtime-direct".to_string(),
            team: Some("test-team".parse::<TeamName>().expect("team")),
            agent: Some("recipient".parse::<AgentName>().expect("agent")),
        };

        append_notification_log_at_path(&notification_path, &event).expect("direct log append");

        let direct_events = read_notification_events(&notification_path);
        assert_eq!(direct_events.len(), 1);
        assert_eq!(direct_events[0].detail, "runtime-direct");
    }

    #[test]
    fn local_non_claude_outbound_rejects_oversized_payloads() {
        let tempdir = tempdir().expect("tempdir");
        let output_path = tempdir.path().join("non_claude_outbound.jsonl");
        let runtime = LocalFileNonClaudeOutbound::new_for_test_with_path(output_path.clone());
        let oversized_body = "a".repeat(MAX_NON_CLAUDE_PAYLOAD_BYTES + 1);

        let error = crate::boundary::NonClaudeOutbound::deliver_payloads(
            &runtime,
            crate::boundary::NonClaudeOutboundDeliveryRequest {
                team: TeamName::from_validated("test-team"),
                agent: AgentName::from_validated("recipient"),
                recipient_pane_id: None,
                messages: vec![InboxMessage {
                    text: oversized_body,
                    ..message()
                }],
            },
        )
        .expect_err("oversized non-claude payload must fail");

        assert!(error.is(atm_error::ATM_MAILBOX_WRITE_FAILED));
        assert!(atm_error::render(&error).contains("exceeded"));
        assert!(atm_error::render(&error).contains("Recovery:"));
        assert!(!output_path.exists());
    }

    #[test]
    fn task_store_reports_the_not_installed_error() {
        let roster = atm_runtime_test_support::build_write_through_roster_for_test(Arc::new(
            UnusedRuntimeStore,
        ))
        .expect("empty write-through roster fixture");
        let runtime = super::LocalServiceRuntime::new_with_delivery_boundaries(
            Arc::new(UnusedRuntimeStore),
            roster,
            Arc::new(UnusedRuntimeStore),
            Arc::new(super::LocalFileNonClaudeOutbound::new()),
        );

        let error = match runtime.task_store() {
            Ok(_) => panic!("task store is not installed"),
            Err(error) => error,
        };

        assert!(error.is(atm_error::ATM_DAEMON_UNAVAILABLE));
        assert!(
            atm_error::render(&error)
                .starts_with("the task store was not installed in this runtime")
        );
    }

    fn hook_store_runtime() -> super::LocalServiceRuntime {
        let roster = atm_runtime_test_support::build_write_through_roster_for_test(Arc::new(
            UnusedRuntimeStore,
        ))
        .expect("empty write-through roster fixture");
        super::LocalServiceRuntime::new_with_delivery_boundaries(
            Arc::new(UnusedRuntimeStore),
            roster,
            Arc::new(UnusedRuntimeStore),
            Arc::new(super::LocalFileNonClaudeOutbound::new()),
        )
    }

    #[test]
    fn hook_and_cron_stores_report_the_not_installed_error() {
        let runtime = hook_store_runtime();
        for (result, name) in [
            (
                runtime.hook_registration_store().map(|_| ()),
                "hook registration",
            ),
            (runtime.cron_schedule_store().map(|_| ()), "cron schedule"),
        ] {
            let error = result.expect_err("store is not installed");
            assert!(error.is(atm_error::ATM_DAEMON_UNAVAILABLE));
            assert!(atm_error::render(&error).starts_with(&format!(
                "the {name} store was not installed in this runtime"
            )));
        }
    }

    #[test]
    fn installed_hook_and_cron_stores_are_returned() {
        let hooks: Arc<dyn crate::boundary::HookRegistrationStore> =
            Arc::new(atm_runtime_test_support::InMemoryHookRegistrationStore::default());
        let schedules: Arc<dyn crate::boundary::CronScheduleStore> =
            Arc::new(atm_runtime_test_support::InMemoryCronScheduleStore::default());
        let runtime = hook_store_runtime()
            .with_hook_registration_store(Arc::clone(&hooks))
            .with_cron_schedule_store(Arc::clone(&schedules));
        assert!(Arc::ptr_eq(
            &hooks,
            &runtime.hook_registration_store().expect("hook store")
        ));
        assert!(Arc::ptr_eq(
            &schedules,
            &runtime.cron_schedule_store().expect("cron store")
        ));
    }

    #[test]
    fn graft_lease_cache_avoids_a_control_path_lookup_per_local_admission() {
        let now = std::time::Instant::now();
        let cache = GraftReceiverLeaseCache::with_test_clock(Duration::from_secs(1), now);
        let team = TeamName::from_validated("test-team");
        let agent = AgentName::from_validated("recipient");
        let durable_lookups = AtomicUsize::new(0);

        for _ in 0..64 {
            assert_eq!(
                cache
                    .load(&team, &agent, WAIT_CEILING, |_| {
                        durable_lookups.fetch_add(1, Ordering::Relaxed);
                        Ok(None)
                    })
                    .expect("lease cache lookup"),
                None
            );
        }
        assert_eq!(
            durable_lookups.load(Ordering::Relaxed),
            1,
            "a local admission burst must load an absent graft lease once, not borrow the control path per message"
        );

        cache.invalidate(&team, &agent);
        cache
            .load(&team, &agent, WAIT_CEILING, |_| {
                durable_lookups.fetch_add(1, Ordering::Relaxed);
                Ok(None)
            })
            .expect("lookup after receiver lifecycle invalidation");
        assert_eq!(
            durable_lookups.load(Ordering::Relaxed),
            2,
            "registration, refresh, unregistration, and unreachable updates must invalidate the lease snapshot"
        );

        let expiry_cache = GraftReceiverLeaseCache::with_test_clock(Duration::from_secs(1), now);
        for offset in [Duration::ZERO, Duration::from_secs(1)] {
            expiry_cache.set_test_clock(now + offset);
            expiry_cache
                .load(&team, &agent, WAIT_CEILING, |_| {
                    durable_lookups.fetch_add(1, Ordering::Relaxed);
                    Ok(None)
                })
                .expect("lookup after lease snapshot expiry");
        }
        assert_eq!(
            durable_lookups.load(Ordering::Relaxed),
            4,
            "an expired receiver snapshot must re-read durable state instead of surviving a restart"
        );
    }

    #[test]
    fn graft_lease_cache_does_not_serialize_unrelated_durable_misses() {
        let cache = Arc::new(GraftReceiverLeaseCache::default());
        let first_team = TeamName::from_validated("first-team");
        let second_team = TeamName::from_validated("second-team");
        let agent = AgentName::from_validated("recipient");
        let (first_started_tx, first_started_rx) = mpsc::sync_channel(1);
        let (release_first_tx, release_first_rx) = mpsc::channel();
        let (second_done_tx, second_done_rx) = mpsc::sync_channel(1);

        std::thread::scope(|scope| {
            let first_cache = Arc::clone(&cache);
            let first_team = first_team.clone();
            let first_agent = agent.clone();
            let first = scope.spawn(move || {
                first_cache
                    .load(&first_team, &first_agent, WAIT_CEILING, |_| {
                        first_started_tx.send(()).expect("announce first lookup");
                        release_first_rx
                            .recv_timeout(WAIT_CEILING)
                            .expect("release first lookup");
                        Ok(None)
                    })
                    .expect("first cache lookup");
            });
            first_started_rx
                .recv_timeout(WAIT_CEILING)
                .expect("first lookup started");

            let second_cache = Arc::clone(&cache);
            let second_agent = agent.clone();
            scope.spawn(move || {
                let result =
                    second_cache.load(&second_team, &second_agent, WAIT_CEILING, |_| Ok(None));
                second_done_tx.send(result).expect("report second lookup");
            });

            let second_result = second_done_rx.recv_timeout(WAIT_CEILING);
            release_first_tx.send(()).expect("release first lookup");
            second_result
                .expect("an unrelated cache miss must not wait behind the first durable lookup")
                .expect("second cache lookup");
            first.join().expect("first lookup thread");
        });
    }

    /// A durable lease fixture; only its identity matters to the cache, which
    /// never inspects the value it is asked to retain.
    fn registered_lease() -> atm_storage::GraftReceiverLease {
        atm_storage::GraftReceiverLease {
            endpoint: std::net::SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                0,
            ),
            capability: atm_storage::LocalCapability::generate().expect("capability"),
            owner_generation: atm_storage::OwnerGeneration::new(ulid::Ulid::generate().to_string())
                .expect("owner generation"),
            registered_at: Utc::now(),
            last_seen_at: Utc::now(),
            unreachable_since: None,
        }
    }

    /// QA-001 / ATM-QA-009: `invalidate` racing an in-flight `load` on the
    /// *same* key. Per-key coalescing is what makes this reachable: a
    /// receiver lifecycle mutation can land while an admission is already
    /// inside its durable lookup, and the value that lookup read before the
    /// mutation must not survive it.
    ///
    /// Every wait is released by an observed event, never by elapsed time:
    /// the durable lookup blocks on a channel until this test releases it, so
    /// the invalidation is issued while the lookup is provably in flight.
    /// Both waiters signal once they reach the in-flight entry; every
    /// permitted completion order must satisfy the same invariants.
    #[test]
    fn graft_lease_cache_invalidation_racing_a_same_key_load_never_serves_a_stale_lease() {
        invalidate_a_lease_lookup_in_flight();
    }

    /// The shared state one `invalidate`-versus-`load` race is run against: a
    /// cache holding no snapshot yet, and durable state that starts at a
    /// registered lease and is unregistered mid-race.
    struct LeaseRaceFixture {
        cache: Arc<GraftReceiverLeaseCache>,
        team: TeamName,
        agent: AgentName,
        lease: atm_storage::GraftReceiverLease,
        durable_lease: Arc<std::sync::Mutex<Option<atm_storage::GraftReceiverLease>>>,
        durable_lookups: Arc<AtomicUsize>,
    }

    impl LeaseRaceFixture {
        fn new() -> Self {
            let lease = registered_lease();
            Self {
                cache: Arc::new(GraftReceiverLeaseCache::with_test_clock(
                    Duration::from_secs(1),
                    std::time::Instant::now(),
                )),
                team: TeamName::from_validated("test-team"),
                agent: AgentName::from_validated("recipient"),
                durable_lease: Arc::new(std::sync::Mutex::new(Some(lease.clone()))),
                durable_lookups: Arc::new(AtomicUsize::new(0)),
                lease,
            }
        }

        /// One counted read of durable receiver state, as a durable lookup
        /// passed to [`GraftReceiverLeaseCache::load`] would perform.
        fn durable_read(&self) -> Option<atm_storage::GraftReceiverLease> {
            self.durable_lookups.fetch_add(1, Ordering::SeqCst);
            self.durable_lease.lock().expect("durable lease").clone()
        }

        /// The receiver unregisters: durable state goes from a registered
        /// lease to none.
        fn unregister(&self) {
            *self.durable_lease.lock().expect("durable lease") = None;
        }
    }

    /// One `invalidate`-versus-`load` race on a single key.
    ///
    /// # Panics
    ///
    /// Panics if a waiter is served the pre-invalidation lease after the
    /// invalidation completed, if `invalidate` returns while the lookup it
    /// raced is still running, or if any participant fails to make progress
    /// within [`WAIT_CEILING`].
    fn invalidate_a_lease_lookup_in_flight() {
        let fixture = LeaseRaceFixture::new();
        race_invalidate_against_an_in_flight_lookup(&fixture);
        assert_no_stale_lease_survives_the_invalidation(&fixture);
    }

    /// Drives the race itself: a durable lookup held in flight by a channel, a
    /// same-key admission coalesced onto it, and an `invalidate` issued while
    /// that lookup is provably still running.
    fn race_invalidate_against_an_in_flight_lookup(fixture: &LeaseRaceFixture) {
        let lookup_returned = std::sync::atomic::AtomicBool::new(false);
        let (lookup_started_tx, lookup_started_rx) = mpsc::sync_channel(1);
        let (release_lookup_tx, release_lookup_rx) = mpsc::channel();
        let (load_wait_tx, load_wait_rx) = mpsc::channel();
        let (invalidate_wait_tx, invalidate_wait_rx) = mpsc::channel();
        let entry = fixture
            .cache
            .entry(&(fixture.team.clone(), fixture.agent.clone()));
        *entry.load_wait_observer.lock().expect("load observer") = Some(load_wait_tx);
        *entry
            .invalidate_wait_observer
            .lock()
            .expect("invalidate observer") = Some(invalidate_wait_tx);
        let (waiter_done_tx, waiter_done_rx) = mpsc::sync_channel(1);
        let (invalidated_tx, invalidated_rx) = mpsc::sync_channel(1);

        std::thread::scope(|scope| {
            let returned = &lookup_returned;
            let loader = scope.spawn(move || {
                fixture
                    .cache
                    .load(&fixture.team, &fixture.agent, WAIT_CEILING, |_| {
                        // Reads durable state before the unregistration below
                        // and returns after it: exactly the ordering that
                        // would let a stale lease outlive the mutation.
                        let lease = fixture.durable_read();
                        lookup_started_tx.send(()).expect("announce durable lookup");
                        release_lookup_rx
                            .recv_timeout(WAIT_CEILING)
                            .expect("release durable lookup");
                        returned.store(true, Ordering::SeqCst);
                        Ok(lease)
                    })
                    .expect("in-flight lease lookup")
            });
            lookup_started_rx
                .recv_timeout(WAIT_CEILING)
                .expect("the durable lookup is in flight");

            // A second admission for the same receiver coalesces onto the
            // in-flight lookup instead of starting its own.
            scope.spawn(move || {
                let result =
                    fixture
                        .cache
                        .load(&fixture.team, &fixture.agent, WAIT_CEILING, |_| {
                            Ok(fixture.durable_read())
                        });
                waiter_done_tx
                    .send(result)
                    .expect("report coalesced waiter");
            });

            load_wait_rx
                .recv_timeout(WAIT_CEILING)
                .expect("coalesced waiter is blocked on the in-flight lookup");
            fixture.unregister();
            scope.spawn(move || {
                fixture.cache.invalidate(&fixture.team, &fixture.agent);
                // Observed inside the racing thread: returning here while the
                // raced lookup is still running would let its older value be
                // cached after the mutation completed.
                let observed = returned.load(Ordering::SeqCst);
                invalidated_tx.send(observed).expect("report invalidation");
            });
            invalidate_wait_rx
                .recv_timeout(WAIT_CEILING)
                .expect("invalidation is blocked on the in-flight lookup");

            release_lookup_tx.send(()).expect("release durable lookup");
            assert_race_participants_agree(fixture, loader, &invalidated_rx, &waiter_done_rx);
        });
    }

    /// The invariants every interleaving of the race must satisfy.
    fn assert_race_participants_agree(
        fixture: &LeaseRaceFixture,
        loader: std::thread::ScopedJoinHandle<'_, Option<atm_storage::GraftReceiverLease>>,
        invalidated_rx: &mpsc::Receiver<bool>,
        waiter_done_rx: &mpsc::Receiver<
            Result<Option<atm_storage::GraftReceiverLease>, crate::service_runtime::Error>,
        >,
    ) {
        assert_eq!(
            loader.join().expect("loader thread"),
            Some(fixture.lease.clone()),
            "the in-flight lookup returns the state it read, not a torn value"
        );
        assert!(
            invalidated_rx
                .recv_timeout(WAIT_CEILING)
                .expect("invalidation must not deadlock behind the in-flight lookup"),
            "invalidate must not return while the lookup it raced is still running, or \
             a lookup that began before the receiver mutation could be cached after it"
        );

        let waited = waiter_done_rx
            .recv_timeout(WAIT_CEILING)
            .expect("a coalesced waiter must not deadlock behind the invalidation")
            .expect("coalesced waiter lookup");
        assert!(
            waited.is_none() || waited == Some(fixture.lease.clone()),
            "a coalesced waiter is served one of the two durable states, never a \
             synthesized one"
        );
    }

    /// The invalidation has completed. Well inside the snapshot TTL, the next
    /// admission must still observe post-invalidation durable state.
    fn assert_no_stale_lease_survives_the_invalidation(fixture: &LeaseRaceFixture) {
        let after_invalidation = fixture
            .cache
            .load(&fixture.team, &fixture.agent, WAIT_CEILING, |_| {
                Ok(fixture.durable_read())
            })
            .expect("lookup after invalidation");
        assert_eq!(
            after_invalidation, None,
            "no load after a completed invalidation may be served the pre-invalidation lease"
        );
        assert!(
            fixture.durable_lookups.load(Ordering::SeqCst) >= 2,
            "an invalidation that raced an in-flight lookup must still force a fresh \
             durable read rather than retaining the raced snapshot"
        );
    }

    // RBP-F001/RBP-F003: `graft_store_error` is the single canonical
    // `GraftEndpointStoreError` -> `Error` mapping. This covers all three
    // variants, including the ADR-056-reserved `AlreadyActive` (RBP-F003:
    // never constructed by the only production implementer today, but the
    // mapping for it must still be exercised and correct for the day a
    // caller that cannot prove same-host exclusivity needs it).
    #[test]
    fn graft_store_error_maps_all_variants_and_preserves_storage_code_and_cause() {
        use crate::service_runtime::graft_store_error;
        use atm_storage::contract::GraftEndpointStoreError;

        let not_owner = graft_store_error(GraftEndpointStoreError::NotOwner);
        assert!(not_owner.is(atm_error::ATM_GRAFT_RECEIVER_NOT_OWNER));

        let already_active = graft_store_error(GraftEndpointStoreError::AlreadyActive);
        assert!(already_active.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
        assert!(atm_error::render(&already_active).contains("already active"));

        // A representative backend failure code distinct from the generic
        // `daemon_unavailable` this used to collapse into (RBP-F001): the
        // original code and cause survive the round trip through `Storage`.
        let storage_error = graft_store_error(GraftEndpointStoreError::Storage {
            code: atm_error::ATM_MAILBOX_WRITE_FAILED,
            message: "disk full".to_string(),
            cause: Some("ENOSPC".to_string()),
        });
        assert!(storage_error.is(atm_error::ATM_MAILBOX_WRITE_FAILED));
        assert!(atm_error::render(&storage_error).starts_with("disk full"));
        assert_eq!(
            atm_error::ErrorWire::of(&storage_error).cause.as_deref(),
            Some("ENOSPC")
        );
    }
}
