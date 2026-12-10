//! The host dispatcher. Identity comes only from the host-side instance table, never from call
//! arguments. Every instance holds a lease: invalidation cancels it before the table is cleared,
//! and each blocking or await boundary checks it, so a revoked call performs no side effect and
//! returns `stale`. Each call runs under one absolute deadline on a runtime the broker owns.
use super::data_source::PluginDataSource;
use super::dto::{host_error, safe_dialog_text};
use super::fetch::{self, PinnedResolver, Resolver, FETCH_DEADLINE_CAP};
use super::permissions::{self, Grants};
use super::phone::{self, MatchCursor, NoPhoneRules, PhoneRulesPort, PhoneWriteGates, WriteBudget};
use super::storage::PluginStorage;
use peppy_phone_rules::{validate_rule_set, RuleSet};
use peppy_plugin_api::{
    phone_rules_required_permissions, CallContext, ContactsSearchArgs, ContextCurrentResult,
    ConversationsListArgs, FetchRequest, FetchResponse, HostDispatcher, HostError, HostErrorCode,
    MediaReadArgs, MessagesPageArgs, Permission, PhoneGateway, PhoneGatewaysResult,
    PhoneMatchesPageArgs, PhoneMatchesPageResult, PhoneRulesClearArgs, PhoneRulesGetArgs,
    PhoneRulesSetArgs, PhoneRulesWriteResult, StorageEmptyResult, StorageKeyArgs,
    StorageKeysResult, StorageSetArgs, StorageValueResult,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::Instant;
use tokio::runtime::Handle;
use tokio::sync::{oneshot, watch};

const DEFAULT_CONVERSATION_LIMIT: u32 = 50;
const DEFAULT_MESSAGE_LIMIT: u32 = 50;
const DEFAULT_CONTACT_LIMIT: u32 = 20;
const DEFAULT_PHONE_MATCH_LIMIT: u32 = 50;
const MAX_SEARCH_CHARS: usize = 100;

/// What a loaded plugin instance is, as the host recorded it when it was loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub plugin_id: String,
    /// The manifest's name, copied from the installed package. Plugin code cannot change it.
    pub plugin_name: String,
    pub binding: String,
    pub tree_hash: String,
    pub grant_revision: u64,
}

/// The kind of call a running instance is serving. The lifecycle sets it around each sandbox
/// call; between calls it is `Render`, so an instance that never announced itself is treated
/// as rendering and refused every write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallPhase {
    Render,
    Action,
}

pub struct InstanceSpec {
    pub identity: Identity,
    pub permissions: Grants,
    pub origins: Vec<String>,
    pub storage: Arc<PluginStorage>,
}

/// Cancellation shared by one instance and every call running for it. Invalidation cancels it
/// before the table is cleared; each boundary calls `check`, or waits on `cancelled` while it
/// blocks.
#[derive(Debug)]
pub struct Lease {
    epoch: u64,
    cancelled: watch::Sender<bool>,
}

impl Lease {
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            cancelled: watch::channel(false).0,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn cancel(&self) {
        self.cancelled.send_replace(true);
    }

    pub fn check(&self) -> Result<(), HostError> {
        if *self.cancelled.borrow() {
            Err(stale())
        } else {
            Ok(())
        }
    }

    /// Completes as soon as the lease is cancelled, including when that happened before the call.
    pub async fn cancelled(&self) {
        let mut receiver = self.cancelled.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

/// Most conversation ids one instance may hold as disclosed.
pub(crate) const MAX_DISCLOSED_CONVERSATIONS: usize = 10_000;

/// Conversation ids the host has disclosed to one instance. An `open` result may name only these.
/// At the cap the least recently disclosed id is evicted.
#[derive(Default)]
pub(crate) struct Disclosed {
    sequence: u64,
    ids: HashMap<String, u64>,
    order: VecDeque<(u64, String)>,
}

impl Disclosed {
    pub(crate) fn insert(&mut self, conversation_id: &str) {
        self.sequence += 1;
        if !self.ids.contains_key(conversation_id) && self.ids.len() == MAX_DISCLOSED_CONVERSATIONS
        {
            while let Some((sequence, id)) = self.order.pop_front() {
                if self.ids.get(&id).copied() == Some(sequence) {
                    self.ids.remove(&id);
                    break;
                }
            }
        }
        let id = conversation_id.to_owned();
        self.ids.insert(id.clone(), self.sequence);
        self.order.push_back((self.sequence, id));
        // Repeated updates of existing ids leave stale queue entries; drop them once they dominate.
        if self.order.len() > self.ids.len().saturating_mul(2).max(64) {
            self.order.retain(|(seq, id)| self.ids.get(id) == Some(seq));
        }
    }

    pub(crate) fn contains(&self, conversation_id: &str) -> bool {
        self.ids.contains_key(conversation_id)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }
}

struct Instance {
    spec: InstanceSpec,
    lease: Arc<Lease>,
    disclosed: Disclosed,
    phase: CallPhase,
}

#[derive(Default)]
struct Table {
    generation: u64,
    next_instance: u64,
    instances: HashMap<u64, Instance>,
    /// Phone-rule writes per plugin id. Kept here, not on the instance, so a reload of the plugin
    /// cannot reset the window; a new broker (a new session) starts with empty budgets.
    writes: HashMap<String, WriteBudget>,
}

/// A copy of one instance's grants, taken at the fence. No lock is held while a call runs.
struct Active {
    plugin_name: String,
    permissions: Grants,
    origins: Vec<String>,
    storage: Arc<PluginStorage>,
    lease: Arc<Lease>,
    phase: CallPhase,
}

/// A current-thread runtime owned by the broker. It runs on its own thread; dropping the broker
/// drops `_stop`, which ends that thread.
struct FetchRuntime {
    handle: Handle,
    _stop: oneshot::Sender<()>,
}

impl FetchRuntime {
    fn start() -> Option<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let handle = runtime.handle().clone();
        let (stop, stopped) = oneshot::channel::<()>();
        std::thread::Builder::new()
            .name("plugin-fetch".to_owned())
            .spawn(move || {
                runtime.block_on(async {
                    let _ = stopped.await;
                });
            })
            .ok()?;
        Some(Self {
            handle,
            _stop: stop,
        })
    }
}

pub struct Broker {
    data: Arc<dyn PluginDataSource>,
    resolver: Arc<dyn Resolver>,
    phone: Arc<dyn PhoneRulesPort>,
    phone_gates: Arc<PhoneWriteGates>,
    runtime: Option<FetchRuntime>,
    table: Mutex<Table>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

impl Broker {
    pub fn new(data: Arc<dyn PluginDataSource>) -> Self {
        Self::with_resolver(data, Arc::new(PinnedResolver))
    }

    pub fn with_resolver(data: Arc<dyn PluginDataSource>, resolver: Arc<dyn Resolver>) -> Self {
        Self {
            data,
            resolver,
            phone: Arc::new(NoPhoneRules),
            phone_gates: Arc::default(),
            runtime: FetchRuntime::start(),
            table: Mutex::new(Table::default()),
        }
    }

    /// The vault behind the `phone.*` host methods, and the write gates it shares with the host.
    /// Without a vault, every phone call is unavailable.
    pub fn with_phone(
        mut self,
        phone: Arc<dyn PhoneRulesPort>,
        gates: Arc<PhoneWriteGates>,
    ) -> Self {
        self.phone = phone;
        self.phone_gates = gates;
        self
    }

    /// Records what kind of call `instance` is serving from now on.
    pub fn set_phase(&self, instance: u64, phase: CallPhase) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = table.instances.get_mut(&instance) {
            entry.phase = phase;
        }
    }

    #[cfg(test)]
    pub fn phase_of(&self, instance: u64) -> Option<CallPhase> {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.instances.get(&instance).map(|entry| entry.phase)
    }

    /// Records a loaded instance under the current generation and returns its instance id.
    /// Origins that are not plain HTTPS origins refuse the registration.
    pub fn register(&self, spec: InstanceSpec) -> Option<u64> {
        if !fetch::origins_are_valid(&spec.origins) {
            return None;
        }
        let mut table = self.table.lock().ok()?;
        table.next_instance += 1;
        let instance = table.next_instance;
        let lease = Arc::new(Lease::new(table.generation));
        table.instances.insert(
            instance,
            Instance {
                spec,
                lease,
                disclosed: Disclosed::default(),
                phase: CallPhase::Render,
            },
        );
        Some(instance)
    }

    /// Unloads or removes one instance: its lease is cancelled before it leaves the table.
    pub fn retire(&self, instance: u64) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = table.instances.remove(&instance) {
            entry.lease.cancel();
        }
    }

    /// Records that the host disclosed `conversation_id` to `instance`.
    pub(crate) fn disclose(&self, instance: u64, conversation_id: &str) {
        self.disclose_all(instance, std::iter::once(conversation_id));
    }

    pub(crate) fn disclose_all<'a>(&self, instance: u64, ids: impl IntoIterator<Item = &'a str>) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = table.instances.get_mut(&instance) {
            for id in ids {
                entry.disclosed.insert(id);
            }
        }
    }

    /// Whether `conversation_id` was disclosed to `instance`. Unknown instances disclose nothing.
    pub(crate) fn discloses(&self, instance: u64, conversation_id: &str) -> bool {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table
            .instances
            .get(&instance)
            .is_some_and(|entry| entry.disclosed.contains(conversation_id))
    }

    /// Fences every instance: lock, sign-out, binding change and revocation call this. Each lease
    /// is cancelled before the table is cleared, so calls already in flight stop at their next
    /// boundary.
    pub fn invalidate_all(&self) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in table.instances.values() {
            entry.lease.cancel();
        }
        table.generation += 1;
        table.instances.clear();
    }

    /// Checks the caller's identity against the recorded binding, tree hash and grant revision.
    /// Any mismatch, or a stale generation, is `stale`.
    pub fn verify(&self, ctx: &CallContext, expected: &Identity) -> Result<(), HostError> {
        let table = self.table.lock().map_err(|_| unavailable())?;
        let current = table.generation == ctx.generation;
        match table.instances.get(&ctx.instance) {
            Some(entry)
                if current
                    && entry.lease.epoch() == ctx.generation
                    && entry.spec.identity == *expected
                    && expected.plugin_id == ctx.plugin_id =>
            {
                Ok(())
            }
            _ => Err(stale()),
        }
    }

    fn active(&self, ctx: &CallContext) -> Result<Active, HostError> {
        let table = self.table.lock().map_err(|_| unavailable())?;
        let entry = match table.instances.get(&ctx.instance) {
            Some(entry)
                if table.generation == ctx.generation
                    && entry.lease.epoch() == ctx.generation
                    && entry.spec.identity.plugin_id == ctx.plugin_id =>
            {
                entry
            }
            _ => return Err(stale()),
        };
        Ok(Active {
            plugin_name: entry.spec.identity.plugin_name.clone(),
            permissions: entry.spec.permissions.clone(),
            origins: entry.spec.origins.clone(),
            storage: Arc::clone(&entry.spec.storage),
            lease: Arc::clone(&entry.lease),
            phase: entry.phase,
        })
    }

    fn dispatch(
        &self,
        ctx: &CallContext,
        active: &Active,
        method: &str,
        args: Value,
        deadline: Instant,
    ) -> Result<Value, HostError> {
        match method {
            "context.current" => {
                let _: NoArgs = parse(args)?;
                context_current(ctx)
            }
            "conversations.list" => {
                permissions::require(&active.permissions, Permission::ConversationsList)?;
                let args: ConversationsListArgs = parse(args)?;
                let limit = bounded(args.limit, DEFAULT_CONVERSATION_LIMIT, 1, 100)?;
                guard(active, deadline)?;
                let page = self.data.conversations(limit, args.cursor.as_deref())?;
                self.disclose_all(ctx.instance, page.items.iter().map(|item| item.id.as_str()));
                to_value(page)
            }
            "messages.page" => {
                let args: MessagesPageArgs = parse(args)?;
                permissions::check_messages(&active.permissions, ctx, &args.conversation_id)?;
                let limit = bounded(args.limit, DEFAULT_MESSAGE_LIMIT, 1, 100)?;
                guard(active, deadline)?;
                let page = self.data.messages_page(
                    &args.conversation_id,
                    args.before.as_deref(),
                    limit,
                )?;
                // Only the conversations of the messages actually returned are disclosed.
                self.disclose_all(
                    ctx.instance,
                    page.items
                        .iter()
                        .map(|item| item.as_plugin().conversation_id.as_str()),
                );
                to_value(page.into_wire())
            }
            "contacts.search" => {
                permissions::require(&active.permissions, Permission::ContactsRead)?;
                let args: ContactsSearchArgs = parse(args)?;
                let chars = args.query.chars().count();
                if !(1..=MAX_SEARCH_CHARS).contains(&chars) {
                    return Err(invalid("The contact search query is invalid."));
                }
                let limit = bounded(args.limit, DEFAULT_CONTACT_LIMIT, 1, 50)?;
                guard(active, deadline)?;
                to_value(self.data.contacts_search(&args.query, limit)?)
            }
            "media.read" => {
                let args: MediaReadArgs = parse(args)?;
                let scope = permissions::media_scope(&active.permissions, ctx)?;
                guard(active, deadline)?;
                to_value(self.data.media(&args.attachment_id, &scope)?)
            }
            "storage.get" => {
                permissions::require(&active.permissions, Permission::Storage)?;
                let args: StorageKeyArgs = parse(args)?;
                guard(active, deadline)?;
                to_value(StorageValueResult {
                    value: active.storage.get(&args.key, &active.lease)?,
                })
            }
            "storage.set" => {
                permissions::require(&active.permissions, Permission::Storage)?;
                let args: StorageSetArgs = parse(args)?;
                guard(active, deadline)?;
                active.storage.set(&args.key, args.value, &active.lease)?;
                to_value(StorageEmptyResult {})
            }
            "storage.remove" => {
                permissions::require(&active.permissions, Permission::Storage)?;
                let args: StorageKeyArgs = parse(args)?;
                guard(active, deadline)?;
                active.storage.remove(&args.key, &active.lease)?;
                to_value(StorageEmptyResult {})
            }
            "storage.keys" => {
                permissions::require(&active.permissions, Permission::Storage)?;
                let _: NoArgs = parse(args)?;
                guard(active, deadline)?;
                to_value(StorageKeysResult {
                    keys: active.storage.keys(&active.lease)?,
                })
            }
            "fetch.request" => {
                let request: FetchRequest = parse(args)?;
                fetch::validate_origins(&active.origins)?;
                let prepared = fetch::prepare(&active.origins, &request)?;
                guard(active, deadline)?;
                to_value(self.fetch(prepared, &active.lease, deadline)?)
            }
            "phone.gateways" => {
                permissions::require(&active.permissions, Permission::PhoneRules)?;
                let _: NoArgs = parse(args)?;
                guard(active, deadline)?;
                to_value(PhoneGatewaysResult {
                    items: self
                        .phone
                        .gateways()?
                        .into_iter()
                        .map(|gateway| PhoneGateway {
                            gateway_id: gateway.id,
                            label: gateway.label,
                        })
                        .collect(),
                })
            }
            "phone.rules.get" => {
                permissions::require(&active.permissions, Permission::PhoneRules)?;
                let args: PhoneRulesGetArgs = parse(args)?;
                self.require_gateway(&args.gateway_id)?;
                guard(active, deadline)?;
                let stored = self.phone.stored(&args.gateway_id, &ctx.plugin_id)?;
                to_value(phone::rules_result(stored))
            }
            "phone.rules.set" => {
                permissions::require(&active.permissions, Permission::PhoneRules)?;
                refuse_during_render(active)?;
                let args: PhoneRulesSetArgs = parse(args)?;
                let rules = RuleSet { rules: args.rules };
                validate_rule_set(&rules).map_err(|error| invalid(&error.to_string()))?;
                phone::require_permissions(
                    &active.permissions,
                    &phone_rules_required_permissions(&rules),
                )?;
                self.spend_write(&ctx.plugin_id)?;
                self.require_gateway(&args.gateway_id)?;
                let changed = self.gated_write(active, &ctx.plugin_id, deadline, || {
                    self.phone.write(
                        &args.gateway_id,
                        &ctx.plugin_id,
                        &safe_dialog_text(&active.plugin_name),
                        &rules,
                    )
                })?;
                to_value(PhoneRulesWriteResult { changed })
            }
            "phone.rules.clear" => {
                permissions::require(&active.permissions, Permission::PhoneRules)?;
                refuse_during_render(active)?;
                let args: PhoneRulesClearArgs = parse(args)?;
                self.spend_write(&ctx.plugin_id)?;
                self.require_gateway(&args.gateway_id)?;
                let changed = self.gated_write(active, &ctx.plugin_id, deadline, || {
                    self.phone.withdraw(&args.gateway_id, &ctx.plugin_id)
                })?;
                to_value(PhoneRulesWriteResult { changed })
            }
            "phone.matches.page" => {
                permissions::require(&active.permissions, Permission::PhoneRules)?;
                permissions::require(&active.permissions, Permission::MessagesReadAll)?;
                let args: PhoneMatchesPageArgs = parse(args)?;
                let limit = bounded(args.limit, DEFAULT_PHONE_MATCH_LIMIT, 1, 100)?;
                let before = args
                    .before
                    .as_deref()
                    .map(MatchCursor::decode)
                    .transpose()?;
                self.require_gateway(&args.gateway_id)?;
                guard(active, deadline)?;
                let rows =
                    self.phone
                        .matches(&args.gateway_id, &ctx.plugin_id, before.as_ref(), limit)?;
                let next_before = (rows.len() == limit as usize)
                    .then(|| rows.last().map(page_cursor))
                    .flatten();
                to_value(PhoneMatchesPageResult {
                    items: rows.into_iter().map(|row| row.record).collect(),
                    next_before,
                })
            }
            _ => Err(invalid("The host method is unknown.")),
        }
    }

    /// `not_found` unless `gateway_id` is a gateway this desktop holds a capability for.
    fn require_gateway(&self, gateway_id: &str) -> Result<(), HostError> {
        let known = self
            .phone
            .gateways()?
            .iter()
            .any(|gateway| gateway.id == gateway_id);
        if known {
            Ok(())
        } else {
            Err(host_error(
                HostErrorCode::NotFound,
                "That phone is not available.",
            ))
        }
    }

    /// Runs one phone write under the plugin's gate, after the lease check. Lifecycle settlement
    /// takes the same gate, so a write that passed the check finishes before settlement reads the
    /// vault, and a write that gets the gate after a revocation fails the check. Nothing run here
    /// waits for the host lock or the plugin's turn.
    fn gated_write<T>(
        &self,
        active: &Active,
        plugin_id: &str,
        deadline: Instant,
        write: impl FnOnce() -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        self.phone_gates
            .serialize(plugin_id, || -> Result<T, HostError> {
                guard(active, deadline)?;
                write()
            })
    }

    /// Takes one write from the plugin's budget, or refuses with `limit_exceeded`.
    fn spend_write(&self, plugin_id: &str) -> Result<(), HostError> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let budget = table.writes.entry(plugin_id.to_owned()).or_default();
        if budget.spend(Instant::now()) {
            Ok(())
        } else {
            Err(host_error(
                HostErrorCode::LimitExceeded,
                "Too many rule changes. Try again in a minute.",
            ))
        }
    }

    /// Runs the lookup and exchange on the broker's runtime and waits for the outcome. The waiting
    /// thread is released at the deadline even if the runtime is slow to answer.
    fn fetch(
        &self,
        prepared: fetch::PreparedFetch,
        lease: &Arc<Lease>,
        deadline: Instant,
    ) -> Result<FetchResponse, HostError> {
        let runtime = self.runtime.as_ref().ok_or_else(unavailable)?;
        let (outcome_tx, outcome_rx) = mpsc::sync_channel(1);
        let resolver = Arc::clone(&self.resolver);
        let lease = Arc::clone(lease);
        runtime.handle.spawn(async move {
            let outcome = fetch::run(&prepared, resolver, lease, deadline).await;
            let _ = outcome_tx.send(outcome);
        });
        match outcome_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(outcome) => outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(timed_out()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(unavailable()),
        }
    }
}

impl HostDispatcher for Broker {
    fn call(&self, ctx: &CallContext, method: &str, args: Value) -> Result<Value, HostError> {
        self.call_with_deadline(ctx, method, args, Instant::now() + FETCH_DEADLINE_CAP)
    }

    fn call_with_deadline(
        &self,
        ctx: &CallContext,
        method: &str,
        args: Value,
        deadline: Instant,
    ) -> Result<Value, HostError> {
        // Fence before the blocking step; the copied grants are used for the whole call.
        let active = self.active(ctx)?;
        let outcome = self.dispatch(ctx, &active, method, args, deadline);
        // Fence after it: an invalidation that landed mid-call discards the result.
        self.active(ctx)?;
        outcome
    }
}

/// Phone rules are written only from an action, never while a view renders.
fn refuse_during_render(active: &Active) -> Result<(), HostError> {
    match active.phase {
        CallPhase::Render => Err(host_error(
            HostErrorCode::PermissionDenied,
            "Phone rules can be set only from an action.",
        )),
        CallPhase::Action => Ok(()),
    }
}

fn page_cursor(row: &phone::MatchRow) -> String {
    MatchCursor {
        at_ms: row.record.at_ms,
        match_id: row.match_id,
    }
    .encode()
}

/// Checks the lease and the absolute deadline before a side effect.
fn guard(active: &Active, deadline: Instant) -> Result<(), HostError> {
    active.lease.check()?;
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    Ok(())
}

fn context_current(ctx: &CallContext) -> Result<Value, HostError> {
    let surface = ctx
        .surface
        .clone()
        .ok_or_else(|| host_error(HostErrorCode::NotFound, "No surface is open."))?;
    to_value(ContextCurrentResult {
        surface,
        conversation_id: ctx.conversation_id.clone(),
        message_id: ctx.message_id.clone(),
    })
}

fn bounded(value: Option<u32>, default: u32, min: u32, max: u32) -> Result<u32, HostError> {
    let value = value.unwrap_or(default);
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(invalid("A page size is out of range."))
    }
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, HostError> {
    serde_json::from_value(args).map_err(|_| invalid("The host call arguments are invalid."))
}

fn to_value<T: serde::Serialize>(value: T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|_| unavailable())
}

fn invalid(message: &str) -> HostError {
    host_error(HostErrorCode::InvalidArgs, message)
}

fn stale() -> HostError {
    host_error(HostErrorCode::Stale, "The plugin session has changed.")
}

fn timed_out() -> HostError {
    host_error(HostErrorCode::Unavailable, "The host call timed out.")
}

fn unavailable() -> HostError {
    host_error(HostErrorCode::Unavailable, "The host is unavailable.")
}

#[cfg(test)]
mod tests {
    use super::super::data_source::test_support::{FixtureDataSource, MediaOwner};
    use super::super::fetch::test_support::FnResolver;
    use super::super::fetch::Resolution;
    use super::*;
    use peppy_plugin_api::{SurfaceKind, SurfaceRef};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use url::Url;

    const PLUGIN: &str = "com.example.notes";
    const HTTPS_ORIGIN: &str = "https://api.example.com";

    #[test]
    fn disclosure_refresh_preserves_lru_eviction_order() {
        let mut disclosed = Disclosed::default();
        for index in 0..MAX_DISCLOSED_CONVERSATIONS {
            disclosed.insert(&index.to_string());
        }
        disclosed.insert("0");
        disclosed.insert("new");
        assert!(disclosed.contains("0"));
        assert!(!disclosed.contains("1"));
        assert!(disclosed.contains("new"));
        assert_eq!(disclosed.len(), MAX_DISCLOSED_CONVERSATIONS);
    }

    #[test]
    fn disclosure_refresh_keeps_queue_bounded() {
        let mut disclosed = Disclosed::default();
        disclosed.insert("a");
        disclosed.insert("b");
        for _ in 0..1_000 {
            disclosed.insert("a");
            disclosed.insert("b");
            assert!(disclosed.order.len() <= 64);
        }
        assert_eq!(disclosed.len(), 2);
        assert!(disclosed.contains("a") && disclosed.contains("b"));
    }

    fn identity() -> Identity {
        Identity {
            plugin_id: PLUGIN.to_owned(),
            plugin_name: "Notes".to_owned(),
            binding: "vault-a".to_owned(),
            tree_hash: "a".repeat(64),
            grant_revision: 3,
        }
    }

    fn storage_at(plugin_dir: &std::path::Path) -> Arc<PluginStorage> {
        let profile = peppy_crypto::KeyProfile::new(uuid::Uuid::from_u128(9), 1).unwrap();
        let key = super::super::storage::derive_storage_key(&[5; 32], &profile, "vault-a", PLUGIN)
            .unwrap();
        Arc::new(PluginStorage::new(plugin_dir, key, "vault-a", PLUGIN))
    }

    fn storage(dir: &std::path::Path) -> Arc<PluginStorage> {
        storage_at(&dir.join("plugin"))
    }

    fn ctx(instance: u64, generation: u64, conversation: Option<&str>) -> CallContext {
        CallContext {
            plugin_id: PLUGIN.to_owned(),
            instance,
            generation,
            surface: Some(SurfaceRef {
                kind: SurfaceKind::ConversationTab,
                id: "notes".to_owned(),
            }),
            conversation_id: conversation.map(str::to_owned),
            message_id: None,
        }
    }

    fn broker_with(
        permissions: &[Permission],
        origins: &[&str],
        data: FixtureDataSource,
    ) -> (Arc<Broker>, u64, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(Broker::new(Arc::new(data)));
        let instance = broker
            .register(InstanceSpec {
                identity: identity(),
                permissions: permissions.to_vec(),
                origins: origins.iter().map(|origin| (*origin).to_owned()).collect(),
                storage: storage(dir.path()),
            })
            .unwrap();
        (broker, instance, dir)
    }

    /// A broker with one HTTPS instance whose lookups go through `resolver`.
    fn fetching_broker(
        resolver: Arc<dyn Resolver>,
        origins: &[&str],
    ) -> (Arc<Broker>, u64, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(Broker::with_resolver(
            Arc::new(FixtureDataSource::default()),
            resolver,
        ));
        let instance = broker
            .register(InstanceSpec {
                identity: identity(),
                permissions: Vec::new(),
                origins: origins.iter().map(|origin| (*origin).to_owned()).collect(),
                storage: storage(dir.path()),
            })
            .unwrap();
        (broker, instance, dir)
    }

    fn fetch_args(url: &str) -> Value {
        serde_json::json!({ "url": url })
    }

    fn code_of(result: Result<Value, HostError>) -> HostErrorCode {
        result.unwrap_err().code
    }

    fn listener_that_must_not_be_dialled() -> (TcpListener, std::net::SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    fn never_dialled(listener: &TcpListener) -> bool {
        listener
            .accept()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    }

    #[test]
    fn identity_comes_from_the_host_table_not_from_arguments() {
        let (broker, instance, _dir) = broker_with(&[], &[], FixtureDataSource::default());
        assert!(broker
            .call(
                &ctx(instance, 0, Some("c1")),
                "context.current",
                serde_json::json!({})
            )
            .is_ok());
        assert_eq!(
            code_of(broker.call(
                &ctx(instance + 1, 0, None),
                "context.current",
                serde_json::json!({})
            )),
            HostErrorCode::Stale
        );
        assert_eq!(
            code_of(broker.call(
                &ctx(instance, 1, None),
                "context.current",
                serde_json::json!({})
            )),
            HostErrorCode::Stale
        );
        let mut other = ctx(instance, 0, None);
        other.plugin_id = "com.example.other".to_owned();
        assert_eq!(
            code_of(broker.call(&other, "context.current", serde_json::json!({}))),
            HostErrorCode::Stale
        );
        let mut forged = serde_json::json!({ "pluginId": "com.example.other" });
        forged["unexpected"] = serde_json::json!(true);
        assert_eq!(
            code_of(broker.call(&ctx(instance, 0, None), "context.current", forged)),
            HostErrorCode::InvalidArgs
        );
    }

    #[test]
    fn verify_matches_binding_tree_hash_and_grant_revision() {
        let (broker, instance, _dir) = broker_with(&[], &[], FixtureDataSource::default());
        let call = ctx(instance, 0, None);
        assert!(broker.verify(&call, &identity()).is_ok());
        let mut changed_tree = identity();
        changed_tree.tree_hash = "b".repeat(64);
        assert_eq!(
            broker.verify(&call, &changed_tree).unwrap_err().code,
            HostErrorCode::Stale
        );
        let mut changed_grant = identity();
        changed_grant.grant_revision = 4;
        assert_eq!(
            broker.verify(&call, &changed_grant).unwrap_err().code,
            HostErrorCode::Stale
        );
        let mut other_binding = identity();
        other_binding.binding = "vault-b".to_owned();
        assert_eq!(
            broker.verify(&call, &other_binding).unwrap_err().code,
            HostErrorCode::Stale
        );
    }

    #[test]
    fn an_empty_history_page_discloses_no_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(Broker::new(Arc::new(FixtureDataSource::default())));
        let instance = broker
            .register(InstanceSpec {
                identity: identity(),
                permissions: vec![Permission::MessagesReadAll],
                origins: Vec::new(),
                storage: storage(dir.path()),
            })
            .unwrap();
        let page = broker
            .call(
                &ctx(instance, 0, None),
                "messages.page",
                serde_json::json!({ "conversationId": "conv-empty", "limit": 10 }),
            )
            .unwrap();
        assert_eq!(page["items"], serde_json::json!([]));
        assert!(!broker.discloses(instance, "conv-empty"));
    }

    #[test]
    fn lock_or_sign_out_fences_every_instance() {
        let (broker, instance, _dir) = broker_with(
            &[Permission::ConversationsList],
            &[],
            FixtureDataSource::default(),
        );
        assert!(broker
            .call(
                &ctx(instance, 0, None),
                "conversations.list",
                serde_json::json!({})
            )
            .is_ok());
        broker.invalidate_all();
        assert_eq!(
            code_of(broker.call(
                &ctx(instance, 0, None),
                "conversations.list",
                serde_json::json!({})
            )),
            HostErrorCode::Stale
        );
        assert_eq!(
            code_of(broker.call(
                &ctx(instance, 1, None),
                "conversations.list",
                serde_json::json!({})
            )),
            HostErrorCode::Stale
        );
    }

    #[test]
    fn invalidation_while_a_read_is_in_flight_discards_the_result() {
        let data = Arc::new(FixtureDataSource::default());
        let broker = Arc::new(Broker::new(data.clone()));
        let dir = tempfile::tempdir().unwrap();
        let instance = broker
            .register(InstanceSpec {
                identity: identity(),
                permissions: vec![Permission::ConversationsList],
                origins: Vec::new(),
                storage: storage(dir.path()),
            })
            .unwrap();
        let fencer = Arc::clone(&broker);
        *data.on_call.lock().unwrap() = Some(Box::new(move || fencer.invalidate_all()));
        let result = broker.call(
            &ctx(instance, 0, None),
            "conversations.list",
            serde_json::json!({}),
        );
        assert_eq!(code_of(result), HostErrorCode::Stale);
    }

    #[test]
    fn retired_instances_are_stale() {
        let (broker, instance, _dir) = broker_with(&[], &[], FixtureDataSource::default());
        broker.retire(instance);
        assert_eq!(
            code_of(broker.call(
                &ctx(instance, 0, None),
                "context.current",
                serde_json::json!({})
            )),
            HostErrorCode::Stale
        );
    }

    #[test]
    fn open_message_permission_is_scoped_to_the_open_conversation() {
        let (broker, instance, _dir) = broker_with(
            &[Permission::MessagesReadOpen],
            &[],
            FixtureDataSource::default(),
        );
        let open = ctx(instance, 0, Some("c1"));
        assert!(broker
            .call(
                &open,
                "messages.page",
                serde_json::json!({ "conversationId": "c1" })
            )
            .is_ok());
        assert_eq!(
            code_of(broker.call(
                &open,
                "messages.page",
                serde_json::json!({ "conversationId": "c2" })
            )),
            HostErrorCode::PermissionDenied
        );
        assert_eq!(
            code_of(broker.call(
                &ctx(instance, 0, None),
                "messages.page",
                serde_json::json!({ "conversationId": "c1" })
            )),
            HostErrorCode::PermissionDenied
        );
    }

    #[test]
    fn each_method_is_refused_without_its_grant() {
        let (broker, instance, _dir) = broker_with(&[], &[], FixtureDataSource::default());
        let call = ctx(instance, 0, Some("c1"));
        for (method, args) in [
            ("conversations.list", serde_json::json!({})),
            (
                "messages.page",
                serde_json::json!({ "conversationId": "c1" }),
            ),
            ("contacts.search", serde_json::json!({ "query": "a" })),
            ("media.read", serde_json::json!({ "attachmentId": "a1" })),
            ("storage.get", serde_json::json!({ "key": "k" })),
            ("storage.keys", serde_json::json!({})),
        ] {
            assert_eq!(
                code_of(broker.call(&call, method, args)),
                HostErrorCode::PermissionDenied,
                "{method}"
            );
        }
    }

    #[test]
    fn media_read_all_denies_orphan_and_contact_photo_attachments() {
        let mut owners = std::collections::BTreeMap::new();
        owners.insert(
            "in-message".to_owned(),
            MediaOwner::Message {
                conversation: "c1".to_owned(),
            },
        );
        owners.insert("orphan".to_owned(), MediaOwner::Orphan);
        owners.insert("contact-photo".to_owned(), MediaOwner::ContactPhoto);
        let data = FixtureDataSource {
            media_owners: owners,
            ..Default::default()
        };
        let (broker, instance, _dir) = broker_with(
            &[Permission::MediaRead, Permission::MessagesReadAll],
            &[],
            data,
        );
        let call = ctx(instance, 0, None);
        let read = |id: &str| {
            broker.call(
                &call,
                "media.read",
                serde_json::json!({ "attachmentId": id }),
            )
        };
        assert!(read("in-message").is_ok());
        assert_eq!(code_of(read("orphan")), HostErrorCode::NotFound);
        assert_eq!(code_of(read("contact-photo")), HostErrorCode::NotFound);
    }

    #[test]
    fn media_read_open_denies_attachments_of_other_conversations() {
        let mut owners = std::collections::BTreeMap::new();
        owners.insert(
            "in-c1".to_owned(),
            MediaOwner::Message {
                conversation: "c1".to_owned(),
            },
        );
        owners.insert("orphan".to_owned(), MediaOwner::Orphan);
        let data = FixtureDataSource {
            media_owners: owners,
            ..Default::default()
        };
        let (broker, instance, _dir) = broker_with(
            &[Permission::MediaRead, Permission::MessagesReadOpen],
            &[],
            data,
        );
        let read = |conversation: &str, id: &str| {
            broker.call(
                &ctx(instance, 0, Some(conversation)),
                "media.read",
                serde_json::json!({ "attachmentId": id }),
            )
        };
        assert!(read("c1", "in-c1").is_ok());
        assert_eq!(code_of(read("c2", "in-c1")), HostErrorCode::NotFound);
        assert_eq!(code_of(read("c1", "orphan")), HostErrorCode::NotFound);
    }

    #[test]
    fn storage_round_trips_through_the_broker_with_its_grant() {
        let (broker, instance, _dir) =
            broker_with(&[Permission::Storage], &[], FixtureDataSource::default());
        let call = ctx(instance, 0, None);
        broker
            .call(
                &call,
                "storage.set",
                serde_json::json!({ "key": "draft", "value": { "n": 1 } }),
            )
            .unwrap();
        let value = broker
            .call(&call, "storage.get", serde_json::json!({ "key": "draft" }))
            .unwrap();
        assert_eq!(value, serde_json::json!({ "value": { "n": 1 } }));
        let keys = broker
            .call(&call, "storage.keys", serde_json::json!({}))
            .unwrap();
        assert_eq!(keys, serde_json::json!({ "keys": ["draft"] }));
        broker
            .call(
                &call,
                "storage.remove",
                serde_json::json!({ "key": "draft" }),
            )
            .unwrap();
        assert_eq!(
            broker
                .call(&call, "storage.get", serde_json::json!({ "key": "draft" }))
                .unwrap(),
            serde_json::json!({ "value": null })
        );
    }

    #[test]
    fn fetch_refuses_undeclared_origins_without_any_grant() {
        let (broker, instance, _dir) =
            broker_with(&[], &[HTTPS_ORIGIN], FixtureDataSource::default());
        let call = ctx(instance, 0, None);
        assert_eq!(
            code_of(broker.call(
                &call,
                "fetch.request",
                serde_json::json!({ "url": "https://other.example.com/x" })
            )),
            HostErrorCode::InvalidArgs
        );
    }

    #[test]
    fn registration_refuses_origins_that_are_not_plain_https() {
        let dir = tempfile::tempdir().unwrap();
        let broker = Broker::new(Arc::new(FixtureDataSource::default()));
        for origin in [
            "http://api.example.com",
            "https://api.example.com/path",
            "https://127.0.0.1",
            "https://user@api.example.com",
        ] {
            let registered = broker.register(InstanceSpec {
                identity: identity(),
                permissions: Vec::new(),
                origins: vec![origin.to_owned()],
                storage: storage(dir.path()),
            });
            assert!(registered.is_none(), "{origin}");
        }
    }

    #[test]
    fn page_sizes_are_bounded() {
        let (broker, instance, _dir) = broker_with(
            &[Permission::ConversationsList],
            &[],
            FixtureDataSource::default(),
        );
        let call = ctx(instance, 0, None);
        assert_eq!(
            code_of(broker.call(
                &call,
                "conversations.list",
                serde_json::json!({ "limit": 0 })
            )),
            HostErrorCode::InvalidArgs
        );
        assert_eq!(
            code_of(broker.call(
                &call,
                "conversations.list",
                serde_json::json!({ "limit": 101 })
            )),
            HostErrorCode::InvalidArgs
        );
        assert!(broker
            .call(
                &call,
                "conversations.list",
                serde_json::json!({ "limit": 100 })
            )
            .is_ok());
    }

    #[test]
    fn unknown_methods_are_refused() {
        let (broker, instance, _dir) = broker_with(&[], &[], FixtureDataSource::default());
        assert_eq!(
            code_of(broker.call(
                &ctx(instance, 0, None),
                "messages.send",
                serde_json::json!({})
            )),
            HostErrorCode::InvalidArgs
        );
    }

    /// One invalidation event, applied to a broker for one instance.
    type Event = fn(&Broker, u64);

    #[test]
    fn every_invalidation_event_stops_a_lookup_before_any_connection() {
        // Lock and sign-out, binding change and revocation all call `invalidate_all`; unload and
        // remove both retire the instance. Each one lands while DNS is paused.
        let events: [(&str, Event); 2] = [
            ("lock, sign-out, binding change, revocation", |broker, _| {
                broker.invalidate_all()
            }),
            ("unload, remove", |broker, instance| broker.retire(instance)),
        ];
        for (name, event) in events {
            let (listener, address) = listener_that_must_not_be_dialled();
            let (entered_tx, entered_rx) = mpsc::channel();
            let gate = Arc::new(tokio::sync::Notify::new());
            let resolver_gate = Arc::clone(&gate);
            let resolver = FnResolver(move |_url: Url| -> Resolution {
                let entered = entered_tx.clone();
                let gate = Arc::clone(&resolver_gate);
                Box::pin(async move {
                    let _ = entered.send(());
                    gate.notified().await;
                    Ok(vec![address])
                })
            });
            let (broker, instance, _dir) = fetching_broker(Arc::new(resolver), &[HTTPS_ORIGIN]);
            let caller = {
                let broker = Arc::clone(&broker);
                std::thread::spawn(move || {
                    broker.call(
                        &ctx(instance, 0, None),
                        "fetch.request",
                        fetch_args("https://api.example.com/x"),
                    )
                })
            };
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the lookup started");
            event(broker.as_ref(), instance);
            gate.notify_one();
            assert_eq!(
                code_of(caller.join().unwrap()),
                HostErrorCode::Stale,
                "{name}"
            );
            assert!(
                never_dialled(&listener),
                "{name}: a connection was attempted"
            );
        }
    }

    #[test]
    fn every_invalidation_event_stops_a_paused_storage_commit() {
        let events: [(&str, Event); 2] = [
            ("lock, sign-out, binding change, revocation", |broker, _| {
                broker.invalidate_all()
            }),
            ("unload, remove", |broker, instance| broker.retire(instance)),
        ];
        for (name, event) in events {
            let dir = tempfile::tempdir().unwrap();
            let plugin_dir = dir.path().join("plugin");
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let paused = PluginStorage::new(
                &plugin_dir,
                super::super::storage::derive_storage_key(
                    &[5; 32],
                    &peppy_crypto::KeyProfile::new(uuid::Uuid::from_u128(9), 1).unwrap(),
                    "vault-a",
                    PLUGIN,
                )
                .unwrap(),
                "vault-a",
                PLUGIN,
            )
            .on_commit(move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            });
            let broker = Arc::new(Broker::new(Arc::new(FixtureDataSource::default())));
            let instance = broker
                .register(InstanceSpec {
                    identity: identity(),
                    permissions: vec![Permission::Storage],
                    origins: Vec::new(),
                    storage: Arc::new(paused),
                })
                .unwrap();
            let caller = {
                let broker = Arc::clone(&broker);
                std::thread::spawn(move || {
                    broker.call(
                        &ctx(instance, 0, None),
                        "storage.set",
                        serde_json::json!({ "key": "draft", "value": 1 }),
                    )
                })
            };
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the commit started");
            event(broker.as_ref(), instance);
            release_tx.send(()).unwrap();
            assert_eq!(
                code_of(caller.join().unwrap()),
                HostErrorCode::Stale,
                "{name}"
            );
            assert!(!plugin_dir.exists(), "{name}: the folder was recreated");
        }
    }

    #[test]
    fn a_resolver_delayed_past_three_seconds_returns_within_two_and_a_half() {
        let resolver = FnResolver(|_url: Url| -> Resolution {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok(Vec::new())
            })
        });
        let (broker, instance, _dir) = fetching_broker(Arc::new(resolver), &[HTTPS_ORIGIN]);
        let started = Instant::now();
        let result = broker.call(
            &ctx(instance, 0, None),
            "fetch.request",
            fetch_args("https://api.example.com/x"),
        );
        assert_eq!(code_of(result), HostErrorCode::Unavailable);
        assert!(started.elapsed() < Duration::from_millis(2500));
    }

    #[test]
    fn a_near_expired_deadline_makes_no_network_attempt() {
        let lookups = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&lookups);
        let resolver = FnResolver(move |_url: Url| -> Resolution {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        });
        let (broker, instance, _dir) = fetching_broker(Arc::new(resolver), &[HTTPS_ORIGIN]);
        let result = broker.call_with_deadline(
            &ctx(instance, 0, None),
            "fetch.request",
            fetch_args("https://api.example.com/x"),
            Instant::now() + Duration::from_millis(10),
        );
        assert_eq!(code_of(result), HostErrorCode::Unavailable);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn four_delayed_lookups_do_not_block_a_later_fast_job() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let refused = closed.local_addr().unwrap();
        drop(closed);
        let resolver = FnResolver(move |url: Url| -> Resolution {
            if url.host_str() == Some("slow.example.com") {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    Ok(vec![refused])
                })
            } else {
                // The fast lookup fails at once, so the timing below measures only the lookup path,
                // not a refused connection, which Windows takes about two seconds to report.
                Box::pin(async { Err(unavailable()) })
            }
        });
        let (broker, instance, _dir) = fetching_broker(
            Arc::new(resolver),
            &["https://slow.example.com", "https://fast.example.com"],
        );
        let slow: Vec<_> = (0..4)
            .map(|_| {
                let broker = Arc::clone(&broker);
                std::thread::spawn(move || {
                    broker.call_with_deadline(
                        &ctx(instance, 0, None),
                        "fetch.request",
                        fetch_args("https://slow.example.com/x"),
                        Instant::now() + Duration::from_secs(2),
                    )
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        let fast = broker.call(
            &ctx(instance, 0, None),
            "fetch.request",
            fetch_args("https://fast.example.com/x"),
        );
        assert_eq!(code_of(fast), HostErrorCode::Unavailable);
        assert!(started.elapsed() < Duration::from_secs(1));
        for handle in slow {
            let _ = handle.join().unwrap();
        }
    }
}
