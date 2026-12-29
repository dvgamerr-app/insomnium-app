use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::runtime::{Handle, Runtime};

use super::grpc_transport::{DialKey, GrpcEndpoint, ReadyChannel};

const MAX_OWNERS: usize = 128;
const MAX_CHANNELS: usize = 32;
const IDLE_LIFETIME: Duration = Duration::from_secs(60);
const SWEEP_INTERVAL: Duration = Duration::from_secs(15);
const CONNECT_CANCEL_POLL: Duration = Duration::from_millis(25);

#[derive(Default)]
pub(crate) struct Session {
    state: Arc<State>,
}

#[derive(Clone)]
pub(crate) struct Owner {
    state: Arc<State>,
    generation: Arc<Generation>,
}

struct Generation {
    id: String,
    identity: u64,
    retired: AtomicBool,
}

#[derive(Default)]
struct State {
    runtime: Mutex<Option<Runtime>>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    owners: BTreeMap<String, OwnerEntry>,
    channels: BTreeMap<(String, DialKey), ChannelEntry>,
}

struct OwnerEntry {
    policy_id: uuid::Uuid,
    generation: Arc<Generation>,
    used: Instant,
    dns_routes: Option<(String, Vec<DialKey>)>,
}

struct ChannelEntry {
    channel: ReadyChannel,
    used: Instant,
}

pub(super) struct Checkout {
    pub(super) connection: ReadyChannel,
    pub(super) reused: bool,
}

impl Session {
    pub(crate) fn lease(&self, id: &str, identity: u64) -> Result<Owner, String> {
        let now = Instant::now();
        let mut cache = self.state.cache();
        if let Some(entry) = cache.owners.get_mut(id)
            && entry.generation.identity == identity
        {
            entry.used = now;
            return Ok(Owner {
                state: self.state.clone(),
                generation: entry.generation.clone(),
            });
        }
        cache.retire(id);
        if cache.owners.len() == MAX_OWNERS {
            let oldest = cache
                .owners
                .iter()
                .filter(|(_, entry)| Arc::strong_count(&entry.generation) == 1)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(id, _)| id.clone())
                .ok_or("Too many active gRPC request owners")?;
            cache.retire(&oldest);
        }
        let generation = Arc::new(Generation {
            id: id.into(),
            identity,
            retired: AtomicBool::new(false),
        });
        cache.owners.insert(
            id.into(),
            OwnerEntry {
                policy_id: uuid::Uuid::new_v4(),
                generation: generation.clone(),
                used: now,
                dns_routes: None,
            },
        );
        Ok(Owner {
            state: self.state.clone(),
            generation,
        })
    }

    pub(crate) fn retire(&self, id: &str) {
        self.state.cache().retire(id);
    }

    pub(crate) fn clear(&self) {
        let mut cache = self.state.cache();
        for entry in cache.owners.values() {
            entry.generation.retired.store(true, Ordering::Release);
        }
        cache.channels.clear();
        cache.owners.clear();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.clear();
    }
}

impl State {
    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cache
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .channels
            .clear();
        if let Some(runtime) = self
            .runtime
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            runtime.shutdown_background();
        }
    }
}

impl Cache {
    fn check_route(&self, owner: &Generation, key: &DialKey) -> Result<(), String> {
        if self
            .owners
            .get(&owner.id)
            .and_then(|entry| entry.dns_routes.as_ref())
            .is_some_and(|(origin, routes)| origin == &key.origin && !routes.contains(key))
        {
            return Err("gRPC DNS endpoint is no longer a member".into());
        }
        Ok(())
    }

    fn retire(&mut self, id: &str) {
        if let Some(entry) = self.owners.remove(id) {
            entry.generation.retired.store(true, Ordering::Release);
            self.channels.retain(|(owner, _), _| owner != id);
        }
    }

    fn prune(&mut self, now: Instant) {
        self.channels.retain(|_, entry| {
            entry.channel.is_live() && now.saturating_duration_since(entry.used) < IDLE_LIFETIME
        });
    }
}

impl Owner {
    pub(super) fn policy_id(&self) -> Result<uuid::Uuid, String> {
        let cache = self.state.cache();
        self.check()?;
        cache
            .owners
            .get(&self.generation.id)
            .map(|owner| owner.policy_id)
            .ok_or_else(|| "gRPC request owner changed".into())
    }

    async fn dial(
        &self,
        endpoint: GrpcEndpoint,
        cancel: &AtomicBool,
    ) -> Result<ReadyChannel, String> {
        let interrupted = async {
            loop {
                super::check_cancel(cancel)?;
                self.check()?;
                tokio::time::sleep(CONNECT_CANCEL_POLL).await;
            }
        };
        tokio::select! {
            biased;
            result = interrupted => result,
            result = endpoint.connect_ready() => {
                super::check_cancel(cancel)?;
                self.check()?;
                result
            }
        }
    }

    pub(super) fn reconcile_routes(
        &self,
        origin: &str,
        routes: &[DialKey],
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let mut cache = self.state.cache();
        self.check()?;
        super::check_cancel(cancel)?;
        if let Some(owner) = cache.owners.get_mut(&self.generation.id) {
            if owner.dns_routes.as_ref().is_some_and(|(previous, keys)| {
                previous != origin
                    || keys.len() != routes.len()
                    || keys.iter().any(|key| !routes.contains(key))
            }) {
                owner.policy_id = uuid::Uuid::new_v4();
            }
            owner.dns_routes = Some((origin.to_owned(), routes.to_vec()));
        }
        cache.channels.retain(|(id, key), _| {
            id != &self.generation.id || key.origin != origin || routes.contains(key)
        });
        Ok(())
    }

    pub(super) fn check(&self) -> Result<(), String> {
        if self.generation.retired.load(Ordering::Acquire) {
            return Err("gRPC request owner changed".into());
        }
        Ok(())
    }

    pub(super) fn runtime(&self) -> Result<Handle, String> {
        self.check()?;
        let mut shared = self
            .state
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(runtime) = &*shared {
            return Ok(runtime.handle().clone());
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("Insomnium gRPC")
            .enable_all()
            .build()
            .map_err(|error| format!("Could not start gRPC runtime: {error}"))?;
        let handle = runtime.handle().clone();
        let cache = Arc::downgrade(&self.state);
        handle.spawn(async move {
            loop {
                tokio::time::sleep(SWEEP_INTERVAL).await;
                let Some(state) = cache.upgrade() else { break };
                state.cache().prune(Instant::now());
            }
        });
        *shared = Some(runtime);
        Ok(handle)
    }

    pub(super) async fn connect(
        &self,
        endpoint: GrpcEndpoint,
        cancel: &AtomicBool,
        reusable: bool,
    ) -> Result<Checkout, String> {
        super::check_cancel(cancel)?;
        self.check()?;
        let dial = endpoint.key();
        if !reusable {
            self.state.cache().check_route(&self.generation, &dial)?;
            let connection = self.dial(endpoint, cancel).await?;
            super::check_cancel(cancel)?;
            self.check()?;
            self.state.cache().check_route(&self.generation, &dial)?;
            return Ok(Checkout {
                connection,
                reused: false,
            });
        }
        let key = (self.generation.id.clone(), dial);
        {
            let mut cache = self.state.cache();
            super::check_cancel(cancel)?;
            self.check()?;
            cache.check_route(&self.generation, &key.1)?;
            let now = Instant::now();
            cache.prune(now);
            if let Some(entry) = cache.channels.get_mut(&key) {
                entry.used = now;
                return Ok(Checkout {
                    connection: entry.channel.clone(),
                    reused: true,
                });
            }
        }
        let connection = self.dial(endpoint, cancel).await?;
        let mut cache = self.state.cache();
        super::check_cancel(cancel)?;
        self.check()?;
        cache.check_route(&self.generation, &key.1)?;
        let now = Instant::now();
        cache.prune(now);
        if let Some(entry) = cache.channels.get_mut(&key) {
            entry.used = now;
            return Ok(Checkout {
                connection: entry.channel.clone(),
                reused: true,
            });
        }
        if !connection.is_live() {
            return Err("gRPC subchannel closed after acknowledging peer SETTINGS".into());
        }
        if cache.channels.len() == MAX_CHANNELS {
            if let Some(oldest) = cache
                .channels
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            {
                cache.channels.remove(&oldest);
            }
        }
        cache.channels.insert(
            key,
            ChannelEntry {
                channel: connection.clone(),
                used: now,
            },
        );
        Ok(Checkout {
            connection,
            reused: false,
        })
    }

    pub(super) fn discard(&self, route: DialKey, connection: &ReadyChannel) {
        let mut cache = self.state.cache();
        let key = (self.generation.id.clone(), route);
        if cache
            .channels
            .get(&key)
            .is_some_and(|entry| entry.channel.same_transport(connection))
        {
            cache.channels.remove(&key);
        }
    }
}
