use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use super::orca;
use serde::{Deserialize, Deserializer};
use tonic::{Code, Status, codec::CompressionEncoding};
use url::Url;

#[path = "grpc_dns_policy.rs"]
mod grpc_dns_policy;

const MAX_ENDPOINTS: usize = 16;
const MAX_METHOD_CONFIGS: usize = 128;
const MAX_SCHEMA_BYTES: usize = 8 * 1024 * 1024;

pub(super) const MAX_MESSAGE_BYTES: usize = 20 * 1024 * 1024;
pub(super) const SCHEMA_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) enum SchemaSource<'a> {
    Reflection,
    Single(&'a str),
    Files {
        files: BTreeMap<String, String>,
        order: Option<Vec<String>>,
    },
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    #[serde(default)]
    files: BTreeMap<String, String>,
    source_order: Option<Vec<String>>,
    #[serde(default)]
    reflection: bool,
    #[serde(default)]
    json_mode: JsonMode,
    #[serde(default)]
    endpoints: Vec<EndpointInput>,
    #[serde(default, deserialize_with = "explicit_service_config")]
    service_config: Option<ServiceConfig>,
    #[serde(default)]
    dns_service_config: bool,
    #[serde(default)]
    dns_endpoints: bool,
    #[serde(default)]
    compression: Option<Compression>,
    #[serde(default)]
    accept_compression: Vec<Compression>,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum JsonMode {
    #[default]
    ProtoJson,
    Legacy,
    #[serde(skip)]
    LegacyReflection,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EndpointInput {
    Url(String),
    Weighted(WeightedEndpoint),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WeightedEndpoint {
    url: String,
    weight: u16,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ServiceConfig {
    #[serde(default)]
    load_balancing_config: Vec<BTreeMap<String, BTreeMap<String, serde_json::Value>>>,
    #[serde(default)]
    method_config: Vec<MethodConfig>,
    retry_throttling: Option<ThrottleInput>,
}

fn explicit_service_config<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<ServiceConfig>, D::Error> {
    ServiceConfig::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThrottleInput {
    max_tokens: u32,
    token_ratio: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OutlierInput {
    child_policy: Vec<BTreeMap<String, BTreeMap<String, serde_json::Value>>>,
    consecutive_failure_threshold: Option<usize>,
    interval: Option<String>,
    base_ejection_time: Option<String>,
    max_ejection_time: Option<String>,
    max_ejection_percent: Option<usize>,
    success_rate_ejection: Option<SuccessRateInput>,
    failure_percentage_ejection: Option<FailurePercentageInput>,
}

#[derive(Debug, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct SuccessRateInput {
    stdev_factor: u32,
    enforcement_percentage: u32,
    minimum_hosts: usize,
    request_volume: u64,
}

impl Default for SuccessRateInput {
    fn default() -> Self {
        Self {
            stdev_factor: 1900,
            enforcement_percentage: 100,
            minimum_hosts: 5,
            request_volume: 100,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct FailurePercentageInput {
    threshold: u32,
    enforcement_percentage: u32,
    minimum_hosts: usize,
    request_volume: u64,
}

impl Default for FailurePercentageInput {
    fn default() -> Self {
        Self {
            threshold: 85,
            enforcement_percentage: 100,
            minimum_hosts: 5,
            request_volume: 50,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MethodConfig {
    name: Vec<MethodName>,
    timeout: Option<String>,
    wait_for_ready: Option<bool>,
    max_request_message_bytes: Option<usize>,
    max_response_message_bytes: Option<usize>,
    retry_policy: Option<RetryInput>,
    hedging_policy: Option<HedgeInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MethodName {
    #[serde(default)]
    service: String,
    #[serde(default)]
    method: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetryInput {
    max_attempts: usize,
    initial_backoff: String,
    max_backoff: String,
    backoff_multiplier: f64,
    retryable_status_codes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HedgeInput {
    max_attempts: usize,
    hedging_delay: Option<String>,
    #[serde(default)]
    non_fatal_status_codes: Vec<HedgeCode>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum HedgeCode {
    Number(i32),
    Name(String),
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Compression {
    Gzip,
    Deflate,
}

impl From<Compression> for CompressionEncoding {
    fn from(value: Compression) -> Self {
        match value {
            Compression::Gzip => Self::Gzip,
            Compression::Deflate => Self::Deflate,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Balance {
    PickFirst,
    RoundRobin,
    WeightedRoundRobin,
}

impl Balance {
    fn name(self) -> &'static str {
        match self {
            Self::PickFirst => "pick_first",
            Self::RoundRobin => "round_robin",
            Self::WeightedRoundRobin => "weighted_round_robin",
        }
    }
}

pub(super) struct Policy {
    routes: Vec<(Url, u16)>,
    pub(super) discovered: Vec<std::net::IpAddr>,
    pub(super) discovery_origin: Option<Url>,
    balance: Balance,
    pub(super) timeout: Duration,
    pub(super) wait_for_ready: bool,
    pub(super) request_limit: usize,
    pub(super) response_limit: usize,
    pub(super) sent_compression: Option<CompressionEncoding>,
    pub(super) accepted_compression: Vec<CompressionEncoding>,
    pub(super) retry: Option<Retry>,
    pub(super) hedge: Option<Hedge>,
    pub(super) json_mode: JsonMode,
    pub(super) dns_service_config: &'static str,
    pub(super) reuse_reflected_channel: bool,
    throttle: Option<Throttle>,
    outlier: Option<OutlierChain>,
    generation: uuid::Uuid,
    orca: Option<orca::Policy>,
}

struct Throttle {
    tokens: Arc<Mutex<f64>>,
    max_tokens: f64,
    token_ratio: f64,
}

struct OutlierChain {
    layers: Vec<Outlier>,
    states: Arc<Mutex<Vec<OutlierState>>>,
}
#[derive(Debug)]
struct Outlier {
    threshold: Option<usize>,
    duration: Duration,
    max_duration: Duration,
    interval: Duration,
    max_ejected: usize,
    success_rate: Option<SuccessRateInput>,
    failure_percentage: Option<FailurePercentageInput>,
}

struct OutlierState {
    endpoints: BTreeMap<String, EndpointHealth>,
    window_start: Option<Instant>,
}

#[derive(Default)]
struct EndpointHealth {
    failures: usize,
    window_successes: u64,
    window_failures: u64,
    ejections: u32,
    last_observation: Option<Instant>,
    ejected_until: Option<Instant>,
    ejection_reason: Option<&'static str>,
}

#[derive(Clone, Copy)]
pub(super) enum Health {
    Success,
    Failure,
    RpcError,
    TransportFailure,
    Neutral,
}

pub(super) struct Retry {
    pub(super) attempts: usize,
    backoff: Duration,
    max_backoff: Duration,
    multiplier: f64,
    codes: Vec<Code>,
}

pub(super) struct Hedge {
    pub(super) attempts: usize,
    pub(super) delay: Duration,
    codes: Vec<Code>,
}

#[derive(Clone, Copy)]
pub(super) enum Pushback {
    None,
    Wait(Duration),
    Stop,
}

pub(super) fn decode(source: &str) -> Result<(SchemaSource<'_>, PolicyInput), String> {
    let source = source.trim();
    if source.len() > MAX_SCHEMA_BYTES {
        return Err("gRPC schema and policy input exceeds 8 MiB".into());
    }
    let mut envelope = Envelope::default();
    let schema = if source.is_empty() || source.eq_ignore_ascii_case("reflection") {
        SchemaSource::Reflection
    } else if source.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(source)
            .map_err(|error| format!("Invalid gRPC schema JSON: {error}"))?;
        let object = value
            .as_object()
            .ok_or("Expected a gRPC schema JSON object")?;
        if is_envelope(object) {
            envelope = serde_json::from_str::<Envelope>(source)
                .map_err(|error| format!("Invalid gRPC policy envelope: {error}"))?;
            if envelope.reflection {
                if !envelope.files.is_empty() || envelope.source_order.is_some() {
                    return Err(
                        "gRPC reflection and inline schema files are mutually exclusive".into(),
                    );
                }
                if envelope.json_mode == JsonMode::Legacy {
                    envelope.json_mode = JsonMode::LegacyReflection;
                }
                SchemaSource::Reflection
            } else {
                let order = envelope.source_order.take();
                if let Some(order) = &order {
                    let mut seen = BTreeSet::new();
                    if order.len() != envelope.files.len()
                        || order
                            .iter()
                            .any(|name| !envelope.files.contains_key(name) || !seen.insert(name))
                    {
                        return Err(
                            "gRPC sourceOrder must be an exact duplicate-free permutation of files"
                                .into(),
                        );
                    }
                }
                SchemaSource::Files {
                    files: std::mem::take(&mut envelope.files),
                    order,
                }
            }
        } else {
            let files = serde_json::from_value(value)
                .map_err(|error| format!("Expected a .proto filename-to-source map: {error}"))?;
            SchemaSource::Files { files, order: None }
        }
    } else {
        SchemaSource::Single(source)
    };
    Ok((schema, PolicyInput(envelope)))
}

fn is_envelope(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    [
        "files",
        "sourceOrder",
        "reflection",
        "jsonMode",
        "serviceConfig",
        "dnsServiceConfig",
        "dnsEndpoints",
        "endpoints",
        "compression",
        "acceptCompression",
    ]
    .iter()
    .any(|key| object.contains_key(*key))
}

pub(super) fn set_json_mode(
    source: &str,
    legacy: bool,
    inline_name: &str,
) -> Result<String, String> {
    let source = source.trim();
    let (schema, _) = decode(source)?;
    let mut value = if source.starts_with('{') {
        let parsed: serde_json::Value =
            serde_json::from_str(source).map_err(|error| error.to_string())?;
        if parsed.as_object().is_some_and(is_envelope) {
            parsed
        } else {
            serde_json::json!({"files":parsed})
        }
    } else {
        match schema {
            SchemaSource::Reflection => serde_json::json!({"reflection":true}),
            SchemaSource::Single(text) => serde_json::json!({"files":{inline_name:text}}),
            SchemaSource::Files { .. } => return Err("Invalid gRPC schema JSON".into()),
        }
    };
    value["jsonMode"] = serde_json::json!(if legacy { "legacy" } else { "protoJson" });
    let result = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?;
    decode(&result)?;
    Ok(result)
}

pub(super) struct PolicyInput(Envelope);

impl PolicyInput {
    pub(super) fn json_mode(&self) -> JsonMode {
        self.0.json_mode
    }

    pub(super) fn wants_dns(&self) -> bool {
        self.0.dns_service_config && self.0.service_config.is_none()
    }

    pub(super) fn wants_dns_endpoints(&self) -> bool {
        self.0.dns_endpoints && self.0.endpoints.is_empty()
    }

    pub(super) fn select(
        mut self,
        primary: &Url,
        service: &str,
        method: &str,
        has_metadata: bool,
        records: Option<Result<Vec<String>, String>>,
        discovered: Vec<std::net::IpAddr>,
        generation: uuid::Uuid,
    ) -> Result<Policy, String> {
        if let Some(config) = self.0.service_config.take() {
            return self.select_config(
                primary,
                service,
                method,
                has_metadata,
                config,
                "explicit",
                discovered,
                generation,
            );
        }
        let status = if self.0.dns_service_config {
            match records {
                Some(Ok(records)) => {
                    let hostname = std::env::var("COMPUTERNAME").ok();
                    match grpc_dns_policy::select(&records, hostname.as_deref(), dns_bucket()) {
                        Ok(grpc_dns_policy::Selection::Config(config)) => {
                            if let Ok(policy) = self.select_config(
                                primary,
                                service,
                                method,
                                has_metadata,
                                config,
                                "dns",
                                discovered.clone(),
                                generation,
                            ) {
                                return Ok(policy);
                            }
                            "invalid"
                        }
                        Ok(grpc_dns_policy::Selection::NoRecord) => "no-record",
                        Ok(grpc_dns_policy::Selection::NoMatch) => "no-match",
                        Err(()) => "invalid",
                    }
                }
                Some(Err(_)) => "unavailable",
                None => "ineligible-target",
            }
        } else {
            "disabled"
        };
        self.select_config(
            primary,
            service,
            method,
            has_metadata,
            ServiceConfig::default(),
            status,
            discovered,
            generation,
        )
    }

    fn select_config(
        &self,
        primary: &Url,
        service: &str,
        method: &str,
        has_metadata: bool,
        service_config: ServiceConfig,
        dns_service_config: &'static str,
        discovered: Vec<std::net::IpAddr>,
        generation: uuid::Uuid,
    ) -> Result<Policy, String> {
        let Envelope {
            endpoints,
            compression,
            accept_compression,
            json_mode,
            ..
        } = &self.0;
        if endpoints.len() > MAX_ENDPOINTS {
            return Err("gRPC policy supports up to 16 explicit endpoints".into());
        }
        let (balance, wrappers, orca) = select_balance(service_config.load_balancing_config, 0)?;
        let reuse_reflected_channel = endpoints.is_empty()
            && discovered.is_empty()
            && balance == Balance::PickFirst
            && wrappers.is_empty();
        let mut routes = Vec::new();
        let mut origins = BTreeSet::new();
        for item in endpoints {
            let (raw, weight) = match item {
                EndpointInput::Url(raw) => (raw, 1),
                EndpointInput::Weighted(item) => (&item.url, item.weight),
            };
            if weight == 0 || weight > 1000 {
                return Err("gRPC endpoint weight must be from 1 to 1000".into());
            }
            let endpoint =
                Url::parse(raw.trim()).map_err(|_| "Invalid gRPC policy endpoint".to_string())?;
            if endpoint.scheme() != primary.scheme()
                || endpoint.host_str().is_none()
                || endpoint.path() != "/"
                || !endpoint.username().is_empty()
                || endpoint.password().is_some()
                || endpoint.query().is_some()
                || endpoint.fragment().is_some()
            {
                return Err(
                    "gRPC endpoints must be bare HTTP(S) origins using the request URL scheme"
                        .into(),
                );
            }
            if !origins.insert(endpoint.origin().ascii_serialization()) {
                return Err("gRPC policy contains duplicate endpoint origins".into());
            }
            if has_metadata && endpoint.origin() != primary.origin() {
                return Err(
                    "gRPC authorization and metadata can only be sent to the request URL origin"
                        .into(),
                );
            }
            routes.push((endpoint, weight));
        }
        if routes.is_empty() {
            let origin = Url::parse(&primary.origin().ascii_serialization())
                .map_err(|_| "Invalid gRPC request origin".to_string())?;
            if discovered.is_empty() {
                routes.push((origin, 1));
            } else {
                for ip in &discovered {
                    let mut route = origin.clone();
                    route
                        .set_ip_host(*ip)
                        .map_err(|_| "Invalid gRPC DNS endpoint address")?;
                    routes.push((route, 1));
                }
            }
        }
        if accept_compression.len() > 2 {
            return Err("gRPC acceptCompression allows up to two encodings".into());
        }
        let selected = select_method(service_config.method_config, service, method)?;
        let scope = format!("{generation}|{service}");
        let throttle = service_config
            .retry_throttling
            .map(|value| Throttle::new(primary, &scope, value))
            .transpose()?;
        let layers = wrappers
            .into_iter()
            .map(|input| Outlier::new(routes.len(), input))
            .collect::<Result<Vec<_>, _>>()?;
        let policy_scope = format!("{scope}|{}|{layers:?}", balance.name());
        let outlier = if layers.is_empty() {
            None
        } else {
            Some(OutlierChain::new(primary, &policy_scope, &routes, layers)?)
        };

        let orca = orca
            .map(|config| orca::Policy::new(config, primary, &policy_scope, &routes))
            .transpose()?;
        let mut policy = Policy {
            routes,
            discovery_origin: (!discovered.is_empty()).then(|| primary.clone()),
            discovered,
            balance,
            timeout: SCHEMA_TIMEOUT,
            wait_for_ready: false,
            request_limit: MAX_MESSAGE_BYTES,
            response_limit: MAX_MESSAGE_BYTES,
            sent_compression: compression.map(Into::into),
            accepted_compression: accept_compression.iter().copied().map(Into::into).collect(),
            retry: None,
            hedge: None,
            json_mode: *json_mode,
            dns_service_config,
            reuse_reflected_channel,
            generation,
            throttle,
            outlier,
            orca,
        };
        if let Some(configuration) = selected {
            policy.timeout = configuration.timeout;
            policy.wait_for_ready = configuration.wait_for_ready;
            policy.request_limit = configuration.request_limit;
            policy.response_limit = configuration.response_limit;
            policy.retry = configuration.retry;
            policy.hedge = configuration.hedge;
        }
        Ok(policy)
    }
}

fn select_method(
    configs: Vec<MethodConfig>,
    service: &str,
    method: &str,
) -> Result<Option<Selected>, String> {
    if configs.len() > MAX_METHOD_CONFIGS {
        return Err("gRPC service policy exceeds 128 method configurations".into());
    }
    let mut selectors = BTreeSet::new();
    let mut chosen = None;
    for configuration in configs {
        if configuration.name.is_empty() || configuration.name.len() > MAX_METHOD_CONFIGS {
            return Err("Each gRPC method configuration requires 1 to 128 names".into());
        }
        let config = config_values(&configuration)?;
        let mut best = None;
        for name in configuration.name {
            if (!name.method.is_empty() && name.service.is_empty())
                || !valid_name(&name.service, true)
                || !valid_name(&name.method, false)
                || !selectors.insert((name.service.clone(), name.method.clone()))
            {
                return Err("gRPC method config contains invalid or duplicate names".into());
            }
            if (name.service.is_empty() || name.service == service)
                && (name.method.is_empty() || name.method == method)
            {
                let level = u8::from(!name.service.is_empty()) + u8::from(!name.method.is_empty());
                best = Some(best.map_or(level, |old: u8| old.max(level)));
            }
        }
        if let Some(level) = best
            && chosen
                .as_ref()
                .is_none_or(|(previous, _)| level > *previous)
        {
            chosen = Some((level, config));
        }
    }
    Ok(chosen.map(|(_, config)| config))
}

fn dns_bucket() -> u8 {
    static BUCKET: OnceLock<u8> = OnceLock::new();
    *BUCKET.get_or_init(|| {
        loop {
            let sample = uuid::Uuid::new_v4().as_bytes()[0];
            if sample < 200 {
                return sample % 100;
            }
        }
    })
}

fn valid_name(name: &str, qualified: bool) -> bool {
    name.is_empty()
        || (name.len() <= 1024
            && (qualified || !name.contains('.'))
            && name.split('.').all(|part| {
                let mut bytes = part.bytes();
                bytes
                    .next()
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                    && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            }))
}

type BalanceSelection = (Balance, Vec<OutlierInput>, Option<orca::Config>);

fn select_balance(
    configs: Vec<BTreeMap<String, BTreeMap<String, serde_json::Value>>>,
    depth: usize,
) -> Result<BalanceSelection, String> {
    if configs.is_empty() {
        return Ok((Balance::PickFirst, Vec::new(), None));
    }
    if configs.len() > 16 {
        return Err("gRPC loadBalancingConfig exceeds 16 options".into());
    }
    for config in configs {
        if config.len() != 1 {
            return Err("Each gRPC load-balancing option must name one policy".into());
        }
        let (name, settings) = config
            .into_iter()
            .next()
            .ok_or("Missing gRPC load-balancing option")?;
        if name == "outlier_detection" {
            if depth >= 8 {
                return Err("gRPC supports up to 8 nested outlier_detection policies".into());
            }
            let mut outlier =
                serde_json::from_value::<OutlierInput>(serde_json::json!(settings))
                    .map_err(|error| format!("Invalid gRPC outlier_detection settings: {error}"))?;
            if outlier.child_policy.is_empty() {
                return Err("gRPC outlier_detection requires a childPolicy".into());
            }
            let (balance, mut children, orca) =
                select_balance(std::mem::take(&mut outlier.child_policy), depth + 1)?;
            children.insert(0, outlier);
            return Ok((balance, children, orca));
        }
        let supported = match name.as_str() {
            "pick_first" => Balance::PickFirst,
            "round_robin" => Balance::RoundRobin,
            "weighted_round_robin" => Balance::WeightedRoundRobin,
            _ => continue,
        };
        let orca = if supported == Balance::WeightedRoundRobin {
            Some(
                serde_json::from_value(serde_json::json!(settings)).map_err(|error| {
                    format!("Invalid gRPC weighted_round_robin settings: {error}")
                })?,
            )
        } else if !settings.is_empty() {
            return Err(format!("Unsupported settings for gRPC {name} policy"));
        } else {
            None
        };
        return Ok((supported, Vec::new(), orca));
    }
    Err("Supported gRPC load-balancing policies are pick_first, round_robin, weighted_round_robin and outlier_detection".into())
}

struct Selected {
    timeout: Duration,
    wait_for_ready: bool,
    request_limit: usize,
    response_limit: usize,
    retry: Option<Retry>,
    hedge: Option<Hedge>,
}

fn config_values(config: &MethodConfig) -> Result<Selected, String> {
    fn message_limit(value: Option<usize>) -> Result<usize, String> {
        let value = value.unwrap_or(MAX_MESSAGE_BYTES);
        if value == 0 || value > MAX_MESSAGE_BYTES {
            return Err("gRPC message limits must be from 1 byte to 20 MiB".into());
        }
        Ok(value)
    }
    if config.retry_policy.is_some() && config.hedging_policy.is_some() {
        return Err(
            "gRPC method configuration cannot specify both retryPolicy and hedgingPolicy".into(),
        );
    }
    Ok(Selected {
        timeout: config
            .timeout
            .as_deref()
            .map(|text| duration(text, "timeout", 300))
            .transpose()?
            .unwrap_or(SCHEMA_TIMEOUT),
        wait_for_ready: config.wait_for_ready.unwrap_or(false),
        request_limit: message_limit(config.max_request_message_bytes)?,
        response_limit: message_limit(config.max_response_message_bytes)?,
        retry: config.retry_policy.as_ref().map(Retry::parse).transpose()?,
        hedge: config
            .hedging_policy
            .as_ref()
            .map(Hedge::parse)
            .transpose()?,
    })
}

impl Hedge {
    fn parse(input: &HedgeInput) -> Result<Self, String> {
        if input.max_attempts < 2 || input.non_fatal_status_codes.len() > 16 {
            return Err("gRPC hedgingPolicy requires at least 2 attempts and supports up to 16 nonFatalStatusCodes".into());
        }
        let delay = input
            .hedging_delay
            .as_deref()
            .map(|text| bounded_duration(text, "hedgingDelay", Duration::ZERO, 60))
            .transpose()?
            .unwrap_or_default();
        const NAMES: [&str; 17] = [
            "OK",
            "CANCELLED",
            "UNKNOWN",
            "INVALID_ARGUMENT",
            "DEADLINE_EXCEEDED",
            "NOT_FOUND",
            "ALREADY_EXISTS",
            "PERMISSION_DENIED",
            "RESOURCE_EXHAUSTED",
            "FAILED_PRECONDITION",
            "ABORTED",
            "OUT_OF_RANGE",
            "UNIMPLEMENTED",
            "INTERNAL",
            "UNAVAILABLE",
            "DATA_LOSS",
            "UNAUTHENTICATED",
        ];
        let mut codes = Vec::new();
        for entry in &input.non_fatal_status_codes {
            let code = match entry {
                HedgeCode::Number(number) if (1..=16).contains(number) => {
                    Some(Code::from_i32(*number))
                }
                HedgeCode::Name(name) => NAMES
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|(_, known)| known.eq_ignore_ascii_case(name))
                    .map(|(number, _)| Code::from_i32(number as i32)),
                _ => None,
            }
            .ok_or("Invalid gRPC hedging nonFatalStatusCodes value")?;
            if codes.contains(&code) {
                return Err("Duplicate gRPC hedging nonFatalStatusCodes value".into());
            }
            codes.push(code);
        }
        Ok(Self {
            attempts: input.max_attempts.min(5),
            delay,
            codes,
        })
    }

    pub(super) fn non_fatal(&self, status: &Status) -> bool {
        self.codes.contains(&status.code())
    }

    pub(super) fn pushback(status: &Status) -> Pushback {
        let values = status.metadata().get_all("grpc-retry-pushback-ms");
        let mut values = values.iter();
        let Some(value) = values.next() else {
            return Pushback::None;
        };
        if values.next().is_some() {
            return Pushback::Stop;
        }
        match value
            .to_str()
            .ok()
            .filter(|value| {
                value.bytes().all(|byte| byte.is_ascii_digit())
                    && (value.len() == 1 || !value.starts_with('0'))
            })
            .and_then(|value| value.parse::<i32>().ok())
        {
            Some(value) if value >= 0 => Pushback::Wait(Duration::from_millis(value as u64)),
            _ => Pushback::Stop,
        }
    }
}

pub(super) fn duration(text: &str, key: &str, maximum: u64) -> Result<Duration, String> {
    bounded_duration(text, key, Duration::from_nanos(1), maximum)
}

fn bounded_duration(
    text: &str,
    key: &str,
    minimum: Duration,
    maximum: u64,
) -> Result<Duration, String> {
    let lower = format!("{minimum:?}");
    let invalid =
        || format!("gRPC {key} must be a duration from {lower} to {maximum}s, such as 1.5s");
    let text = text.strip_suffix('s').ok_or_else(invalid)?;
    let (seconds, fraction) = text.split_once('.').unwrap_or((text, ""));
    if seconds.is_empty()
        || !seconds.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 9
        || (text.contains('.') && fraction.is_empty())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    let seconds = seconds.parse::<u64>().map_err(|_| invalid())?;
    let nanos = fraction.parse::<u32>().unwrap_or(0) * 10u32.pow(9 - fraction.len() as u32);
    let duration = Duration::new(seconds, nanos);
    if duration < minimum || duration > Duration::from_secs(maximum) {
        return Err(invalid());
    }
    Ok(duration)
}

impl Retry {
    fn parse(value: &RetryInput) -> Result<Self, String> {
        if !(2..=5).contains(&value.max_attempts)
            || !(1.0..=10.0).contains(&value.backoff_multiplier)
            || value.retryable_status_codes.is_empty()
            || value.retryable_status_codes.len() > 16
        {
            return Err("gRPC retry policy requires 2 to 5 attempts, a multiplier from 1 to 10 and retryable codes".into());
        }
        let backoff = duration(&value.initial_backoff, "initialBackoff", 60)?;
        let max_backoff = duration(&value.max_backoff, "maxBackoff", 60)?;
        if backoff > max_backoff {
            return Err("gRPC initialBackoff cannot exceed maxBackoff".into());
        }
        let mut codes = Vec::new();
        for name in &value.retryable_status_codes {
            let code = match name.as_str() {
                "UNKNOWN" => Code::Unknown,
                "DEADLINE_EXCEEDED" => Code::DeadlineExceeded,
                "RESOURCE_EXHAUSTED" => Code::ResourceExhausted,
                "ABORTED" => Code::Aborted,
                "INTERNAL" => Code::Internal,
                "UNAVAILABLE" => Code::Unavailable,
                _ => return Err("Unsupported gRPC retry status code".into()),
            };
            if codes.contains(&code) {
                return Err("Duplicate gRPC retry status code".into());
            }
            codes.push(code);
        }
        Ok(Self {
            attempts: value.max_attempts,
            backoff,
            max_backoff,
            multiplier: value.backoff_multiplier,
            codes,
        })
    }

    pub(super) fn delay(
        &self,
        attempt: usize,
        status: &Status,
        backoff_attempt: &mut usize,
    ) -> Option<Duration> {
        if attempt >= self.attempts || !self.codes.contains(&status.code()) {
            return None;
        }
        match Hedge::pushback(status) {
            Pushback::Stop => None,
            Pushback::Wait(delay) => {
                *backoff_attempt = 1;
                Some(delay)
            }
            Pushback::None => {
                let exponent = backoff_attempt.saturating_sub(1) as i32;
                *backoff_attempt = backoff_attempt.saturating_add(1);
                Some(
                    self.backoff
                        .mul_f64(self.multiplier.powi(exponent))
                        .min(self.max_backoff),
                )
            }
        }
    }

    fn includes(&self, status: &Status) -> bool {
        self.codes.contains(&status.code())
    }
}

static ROTATION: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
static THROTTLES: Mutex<BTreeMap<String, Arc<Mutex<f64>>>> = Mutex::new(BTreeMap::new());
static OUTLIERS: Mutex<BTreeMap<String, Arc<Mutex<Vec<OutlierState>>>>> =
    Mutex::new(BTreeMap::new());

fn state_for<T>(
    table: &Mutex<BTreeMap<String, Arc<Mutex<T>>>>,
    key: String,
    make: impl FnOnce() -> T,
) -> Arc<Mutex<T>> {
    let mut table = table
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if table.len() >= 128 && !table.contains_key(&key) {
        table.pop_first();
    }
    table
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(make())))
        .clone()
}

impl Throttle {
    fn new(primary: &Url, service: &str, input: ThrottleInput) -> Result<Self, String> {
        let milli_tokens = input.token_ratio * 1000.0;
        if !(1..=1000).contains(&input.max_tokens)
            || !(0.001..=1000.0).contains(&input.token_ratio)
            || (milli_tokens - milli_tokens.round()).abs() > 0.000001
        {
            return Err("gRPC retryThrottling requires maxTokens from 1 to 1000 and tokenRatio from 0.001 to 1000 with up to three fractional digits".into());
        }
        let max_tokens = f64::from(input.max_tokens);
        let key = format!(
            "{}|{service}|{max_tokens}|{}",
            primary.origin().ascii_serialization(),
            input.token_ratio
        );
        Ok(Self {
            tokens: state_for(&THROTTLES, key, || max_tokens),
            max_tokens,
            token_ratio: input.token_ratio,
        })
    }

    fn update(&self, delta: f64) -> f64 {
        let mut tokens = self
            .tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *tokens = (((*tokens + delta) * 1000.0).round() / 1000.0).clamp(0.0, self.max_tokens);
        *tokens
    }
}

impl OutlierChain {
    fn new(
        primary: &Url,
        scope: &str,
        routes: &[(Url, u16)],
        layers: Vec<Outlier>,
    ) -> Result<Self, String> {
        let origins = routes
            .iter()
            .map(|(url, _)| url.origin().ascii_serialization())
            .collect::<BTreeSet<_>>();
        let origin = primary.origin().ascii_serialization();
        if origin.len() > 2048 || origins.iter().any(|s| s.len() > 2048) {
            return Err("gRPC outlier_detection endpoint origins exceed 2048 bytes".into());
        }
        let key = format!("{origin}|{scope}|{origins:?}");
        let states = state_for(&OUTLIERS, key, || {
            (0..layers.len())
                .map(|_| OutlierState {
                    endpoints: origins
                        .iter()
                        .cloned()
                        .map(|s| (s, EndpointHealth::default()))
                        .collect(),
                    window_start: None,
                })
                .collect()
        });
        Ok(Self { layers, states })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<OutlierState>> {
        self.states
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn blocked(states: &[OutlierState], now: Instant) -> BTreeSet<String> {
        states
            .iter()
            .flat_map(|state| state.endpoints.iter())
            .filter(|(_, endpoint)| endpoint.ejected(now))
            .map(|(route, _)| route.clone())
            .collect()
    }

    fn record(&self, route: &str, health: Health, now: Instant) -> bool {
        let mut states = self.lock();
        let blocked = Self::blocked(&states, now);
        if blocked.contains(route) {
            return false;
        }
        let allow = blocked.len() + 1 < states[0].endpoints.len();
        let mut ejected = false;
        for (layer, state) in self.layers.iter().zip(states.iter_mut()) {
            ejected |= layer.record(state, route, health, now, allow);
        }
        ejected
    }

    fn refresh(&self, now: Instant) -> Vec<String> {
        let mut states = self.lock();
        let mut blocked = Self::blocked(&states, now);
        let mut changed = Vec::new();
        for (layer, state) in self.layers.iter().zip(states.iter_mut()) {
            changed.extend(layer.refresh(state, &mut blocked, now));
        }
        changed
    }
}

impl Outlier {
    fn new(size: usize, input: OutlierInput) -> Result<Self, String> {
        let percent = input.max_ejection_percent.unwrap_or(10);
        if input
            .consecutive_failure_threshold
            .is_some_and(|value| !(1..=100).contains(&value))
            || percent > 100
        {
            return Err("gRPC outlier_detection requires consecutiveFailureThreshold from 1 to 100 and maxEjectionPercent from 0 to 100".into());
        }
        let valid_sample = |enforcement, hosts, volume| {
            enforcement <= 100
                && (1..=MAX_ENDPOINTS).contains(&hosts)
                && (1..=1_000_000).contains(&volume)
        };
        if input.success_rate_ejection.as_ref().is_some_and(|config| {
            config.stdev_factor > 10_000
                || !valid_sample(
                    config.enforcement_percentage,
                    config.minimum_hosts,
                    config.request_volume,
                )
        }) || input
            .failure_percentage_ejection
            .as_ref()
            .is_some_and(|config| {
                config.threshold > 100
                    || !valid_sample(
                        config.enforcement_percentage,
                        config.minimum_hosts,
                        config.request_volume,
                    )
            })
        {
            return Err("gRPC statistical outlier_detection requires percent values from 0 to 100, stdevFactor from 0 to 10000, minimumHosts from 1 to 16, and requestVolume from 1 to 1000000".into());
        }
        let interval = bounded_duration(
            input.interval.as_deref().unwrap_or("10s"),
            "interval",
            Duration::from_millis(100),
            3600,
        )?;
        let max_duration = duration(
            input.max_ejection_time.as_deref().unwrap_or("300s"),
            "maxEjectionTime",
            3600,
        )?;
        let duration = duration(
            input.base_ejection_time.as_deref().unwrap_or("30s"),
            "baseEjectionTime",
            300,
        )?;
        if max_duration < duration {
            return Err("gRPC maxEjectionTime cannot be shorter than baseEjectionTime".into());
        }
        let max_ejected = (size * percent / 100).min(size.saturating_sub(1));
        Ok(Self {
            threshold: input.consecutive_failure_threshold,
            duration,
            max_duration,
            interval,
            max_ejected,
            success_rate: input.success_rate_ejection,
            failure_percentage: input.failure_percentage_ejection,
        })
    }

    fn refresh(
        &self,
        state: &mut OutlierState,
        blocked: &mut BTreeSet<String>,
        now: Instant,
    ) -> Vec<String> {
        let start = *state.window_start.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start);
        if elapsed < self.interval {
            return Vec::new();
        }
        state.window_start = Some(now);
        let endpoints = &mut state.endpoints;
        let size = endpoints.len();
        let mut remaining = self.max_ejected.saturating_sub(
            endpoints
                .values()
                .filter(|endpoint| endpoint.ejected(now))
                .count(),
        );
        let mut ejected = Vec::new();
        if remaining != 0
            && elapsed < self.interval * 2
            && (self.success_rate.is_some() || self.failure_percentage.is_some())
        {
            let samples = |minimum: u64, failures: bool| {
                let mut rates: Vec<_> = endpoints
                    .iter()
                    .filter_map(|(origin, endpoint)| {
                        let total = endpoint
                            .window_successes
                            .saturating_add(endpoint.window_failures);
                        let count = if failures {
                            endpoint.window_failures
                        } else {
                            endpoint.window_successes
                        };
                        (total >= minimum && !endpoint.ejected(now))
                            .then(|| (origin.clone(), count as f64 / total as f64))
                    })
                    .collect();
                rates.sort_by(|left, right| left.1.total_cmp(&right.1));
                rates
            };
            let mut candidates = Vec::new();
            if let Some(config) = &self.success_rate {
                let rates = samples(config.request_volume, false);
                if rates.len() >= config.minimum_hosts {
                    let count = rates.len() as f64;
                    let average = rates.iter().map(|(_, rate)| rate).sum::<f64>() / count;
                    let sigma = (rates
                        .iter()
                        .map(|(_, rate)| (rate - average).powi(2))
                        .sum::<f64>()
                        / count)
                        .sqrt();
                    let threshold = average - sigma * f64::from(config.stdev_factor) / 1000.0;
                    candidates.extend(rates.into_iter().filter(|(_, rate)| *rate < threshold).map(
                        |(origin, _)| (origin, config.enforcement_percentage, "success-rate"),
                    ));
                }
            }
            if let Some(config) = &self.failure_percentage {
                let rates = samples(config.request_volume, true);
                if rates.len() >= config.minimum_hosts {
                    let threshold = f64::from(config.threshold) / 100.0;
                    candidates.extend(
                        rates
                            .into_iter()
                            .rev()
                            .filter(|(_, rate)| *rate > threshold)
                            .map(|(origin, _)| {
                                (origin, config.enforcement_percentage, "failure-percentage")
                            }),
                    );
                }
            }
            for (origin, enforcement, reason) in candidates {
                if remaining == 0 {
                    break;
                }
                let endpoint = endpoints
                    .get_mut(&origin)
                    .expect("candidate endpoint exists");
                if endpoint.ejected(now)
                    || (blocked.len() + 1 >= size && !blocked.contains(&origin))
                    || enforcement == 0
                    || (enforcement < 100
                        && uuid::Uuid::new_v4().as_u128() % 100 >= u128::from(enforcement))
                {
                    continue;
                }
                self.eject(endpoint, now, reason);
                if blocked.insert(origin.clone()) {
                    ejected.push(origin);
                }
                remaining -= 1;
            }
        }
        for endpoint in endpoints.values_mut() {
            endpoint.window_successes = 0;
            endpoint.window_failures = 0;
            if !endpoint.ejected(now) {
                endpoint.ejections = endpoint.ejections.saturating_sub(1);
            }
        }
        ejected
    }

    fn record(
        &self,
        state: &mut OutlierState,
        route: &str,
        health: Health,
        now: Instant,
        allow_ejection: bool,
    ) -> bool {
        if matches!(health, Health::Neutral) {
            return false;
        }
        if state.window_start.is_some_and(|start| now < start) {
            return false;
        }
        let endpoints = &mut state.endpoints;
        let ejected = endpoints
            .values()
            .filter(|endpoint| endpoint.ejected(now))
            .count();
        let Some(endpoint) = endpoints.get_mut(route) else {
            return false;
        };
        if endpoint.ejected(now) || endpoint.last_observation.is_some_and(|last| now < last) {
            return false;
        }
        endpoint.last_observation = Some(now);
        if self.success_rate.is_some() || self.failure_percentage.is_some() {
            match health {
                Health::Success => {
                    endpoint.window_successes = endpoint.window_successes.saturating_add(1)
                }
                Health::Failure | Health::RpcError => {
                    endpoint.window_failures = endpoint.window_failures.saturating_add(1)
                }
                Health::TransportFailure | Health::Neutral => {}
            }
        }
        match health {
            Health::Success => endpoint.failures = 0,
            Health::Failure | Health::TransportFailure => {
                endpoint.failures = endpoint.failures.saturating_add(1);
                if self
                    .threshold
                    .is_some_and(|threshold| endpoint.failures >= threshold)
                    && allow_ejection
                    && ejected < self.max_ejected
                {
                    self.eject(endpoint, now, "consecutive-failure");
                    endpoint.window_successes = 0;
                    endpoint.window_failures = 0;
                    return true;
                }
            }
            Health::RpcError | Health::Neutral => {}
        }
        false
    }

    fn eject(&self, endpoint: &mut EndpointHealth, now: Instant, reason: &'static str) {
        endpoint.ejections = endpoint.ejections.saturating_add(1);
        let duration = self
            .duration
            .saturating_mul(endpoint.ejections)
            .min(self.max_duration);
        endpoint.eject(now, duration, reason);
        endpoint.last_observation = Some(now);
    }
}

impl EndpointHealth {
    fn ejected(&self, now: Instant) -> bool {
        self.ejected_until.is_some_and(|until| now < until)
    }

    fn eject(&mut self, now: Instant, duration: Duration, reason: &'static str) {
        self.ejected_until = Some(now + duration);
        self.ejection_reason = Some(reason);
        self.failures = 0;
    }
}

impl Policy {
    pub(super) fn hedge_allowed(&self) -> bool {
        self.throttle.as_ref().is_none_or(|throttle| {
            *throttle
                .tokens
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                > throttle.max_tokens / 2.0
        })
    }

    pub(super) fn hedge_failure(&self) -> Option<f64> {
        self.throttle.as_ref().map(|throttle| throttle.update(-1.0))
    }
    pub(super) fn observe_orca(
        &self,
        route: &str,
        reading: orca::Reading,
        now: Instant,
    ) -> Option<&'static str> {
        self.orca
            .as_ref()
            .filter(|policy| !policy.uses_oob())
            .map(|policy| {
                if self.ejected(route, now) {
                    "outlier-ejected"
                } else {
                    policy.observe(route, reading, now)
                }
            })
    }

    pub(super) fn observe_oob(&self, route: &str, reading: orca::Reading) -> &'static str {
        let now = Instant::now();
        if self.ejected(route, now) {
            return "outlier-ejected";
        }
        self.orca
            .as_ref()
            .map_or("disabled", |policy| policy.observe(route, reading, now))
    }

    pub(super) fn orca_probes(&self) -> Vec<(Url, Duration)> {
        self.orca.as_ref().map_or_else(Vec::new, |policy| {
            let now = Instant::now();
            policy.probes(&self.routes, &self.available(now), now)
        })
    }

    pub(super) fn orca_interval(&self) -> Option<Duration> {
        self.orca.as_ref().and_then(orca::Policy::oob_interval)
    }

    fn available(&self, now: Instant) -> Vec<bool> {
        self.routes
            .iter()
            .map(|(url, _)| !self.ejected(&url.origin().ascii_serialization(), now))
            .collect()
    }

    pub(super) fn forget_orca(&self, route: &str) {
        if let Some(policy) = &self.orca {
            policy.forget(route);
        }
    }
    pub(super) fn balance(&self) -> &'static str {
        self.balance.name()
    }

    pub(super) fn retry_failure(&self, status: &Status) -> Option<(bool, f64)> {
        let throttle = self.throttle.as_ref()?;
        let retry = self.retry.as_ref()?;
        if !retry.includes(status) && !matches!(Hedge::pushback(status), Pushback::Stop) {
            return None;
        }
        let tokens = throttle.update(-1.0);
        Some((tokens > throttle.max_tokens / 2.0, tokens))
    }

    pub(super) fn health(&self, route: &str, health: Health, now: Instant) -> bool {
        self.refresh_outliers(now);
        if matches!(health, Health::Success) {
            if let Some(throttle) = &self.throttle {
                throttle.update(throttle.token_ratio);
            }
        }
        let ejected = self
            .outlier
            .as_ref()
            .is_some_and(|outlier| outlier.record(route, health, now));
        if ejected {
            self.forget_orca(route);
        }
        ejected
    }

    pub(super) fn ejected(&self, route: &str, now: Instant) -> bool {
        self.outlier.as_ref().is_some_and(|chain| {
            chain.lock().iter().any(|state| {
                state
                    .endpoints
                    .get(route)
                    .is_some_and(|endpoint| endpoint.ejected(now))
            })
        })
    }

    pub(super) fn refresh_outliers(&self, now: Instant) {
        if let Some(outlier) = &self.outlier {
            for route in outlier.refresh(now) {
                self.forget_orca(&route);
            }
        }
    }

    pub(super) fn health_policy(&self) -> serde_json::Value {
        let throttle = self.throttle.as_ref().map(|state| {
            let tokens = *state.tokens.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            serde_json::json!({"tokens":tokens,"maxTokens":state.max_tokens,"tokenRatio":state.token_ratio})
        });
        let mut report = serde_json::json!({"retryThrottling":throttle,"outlierDetection":null});
        if let Some(chain) = &self.outlier {
            let now = Instant::now();
            let states = chain.lock();
            let layers = chain
                .layers
                .iter()
                .zip(states.iter())
                .map(|(state, statistics)| {
                    let ejected = statistics
                        .endpoints
                        .iter()
                        .filter(|(_, endpoint)| endpoint.ejected(now))
                        .map(|(origin, endpoint)| (origin, endpoint.ejection_reason))
                        .collect::<BTreeMap<_, _>>();
                    serde_json::json!({
                        "threshold":state.threshold,"maxEjected":state.max_ejected,
                        "ejected":ejected.keys().collect::<Vec<_>>(),"ejectionReasons":ejected,
                        "intervalMs":state.interval.as_millis(),
                        "successRateEjection":state.success_rate.is_some(),
                        "failurePercentageEjection":state.failure_percentage.is_some(),
                    })
                })
                .collect::<Vec<_>>();
            report["outlierDetection"] = layers[0].clone();
            if layers.len() > 1 {
                report["outlierLayers"] = serde_json::Value::Array(layers);
                report["aggregateEjected"] = serde_json::json!(OutlierChain::blocked(&states, now));
            }
        }
        report
    }

    pub(super) fn routes(&self) -> Vec<Url> {
        self.routes_at(Instant::now())
    }

    fn routes_at(&self, now: Instant) -> Vec<Url> {
        let available = self.available(now);
        let weighted = self.balance == Balance::WeightedRoundRobin;
        let start = if let Some(start) = self
            .orca
            .as_ref()
            .and_then(|orca| orca.pick(&self.routes, &available, now))
        {
            start
        } else if self.balance == Balance::PickFirst || self.routes.len() == 1 {
            0
        } else {
            let mut weights = self
                .routes
                .iter()
                .zip(&available)
                .map(|((_, weight), available)| {
                    if !available {
                        0
                    } else if weighted {
                        usize::from(*weight)
                    } else {
                        1
                    }
                });
            let total: usize = weights.clone().sum();
            if total == 0 {
                // The caller can recheck eligibility while waiting for a route.
                return self.routes.iter().map(|(route, _)| route.clone()).collect();
            }
            let key = self.routes.iter().fold(
                format!("{}|{}", self.generation, self.balance.name()),
                |mut key, (route, weight)| {
                    use std::fmt::Write as _;
                    let _ = write!(key, "|{route}@{weight}");
                    key
                },
            );
            let mut rotation = ROTATION
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if rotation.len() >= 128 && !rotation.contains_key(&key) {
                rotation.pop_first();
            }
            let index = rotation.entry(key).or_default();
            let mut bucket = *index % total;
            *index = (bucket + 1) % total;
            weights
                .position(|weight| {
                    if bucket < weight {
                        true
                    } else {
                        bucket -= weight;
                        false
                    }
                })
                .unwrap_or_default()
        };
        self.routes
            .iter()
            .cycle()
            .skip(start)
            .take(self.routes.len())
            .map(|(route, _)| route.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_refresh_replaces_members_and_a_lost_ready_channel_is_redialed() {
        use crate::grpc::{
            Session,
            grpc_transport::{DialOverrides, GrpcEndpoint},
        };
        use std::sync::atomic::AtomicBool;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let session = Session::default();
        let owner = session.lease("dns-refresh-fixture", 1).unwrap();
        let cancel = AtomicBool::new(false);
        owner.runtime().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (drop_peer, retired) = tokio::sync::oneshot::channel();
            let (finish, finished) = tokio::sync::oneshot::channel();
            let peer = tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    for stop in [retired, finished] {
                        let (mut socket, _) = listener.accept().await.unwrap();
                        let mut preface = [0; 24];
                        socket.read_exact(&mut preface).await.unwrap();
                        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
                        socket.write_all(b"\0\0\0\x04\0\0\0\0\0").await.unwrap();
                        let mut frame = [0; 9];
                        loop {
                            socket.read_exact(&mut frame).await.unwrap();
                            if frame == *b"\0\0\0\x04\x01\0\0\0\0" {
                                break;
                            }
                            let size = u32::from_be_bytes([0, frame[0], frame[1], frame[2]]);
                            assert!(size <= 4096);
                            socket
                                .read_exact(&mut vec![0; size as usize])
                                .await
                                .unwrap();
                        }
                        stop.await.unwrap();
                        socket
                            .write_all(b"\0\0\x08\x07\0\0\0\0\0\0\0\0\0\0\0\0\0")
                            .await
                            .unwrap();
                    }
                })
                .await
                .unwrap();
            });
            let primary = Url::parse(&format!("http://dns-refresh.invalid:{port}")).unwrap();
            let authority = primary.origin().ascii_serialization();
            let network = DialOverrides::parse("proxy=off", &cancel).unwrap();
            let endpoint = |ip: &str| {
                GrpcEndpoint::for_discovered_ip(&primary, ip.parse().unwrap(), &network).unwrap()
            };
            let live_key = endpoint("127.0.0.1").key();
            owner
                .reconcile_routes(
                    &authority,
                    &[live_key.clone(), endpoint("127.0.0.2").key()],
                    &cancel,
                )
                .unwrap();
            let before = owner.policy_id().unwrap();
            let first = owner
                .connect(endpoint("127.0.0.1"), &cancel, true)
                .await
                .unwrap();
            assert!(!first.reused);
            owner
                .reconcile_routes(
                    &authority,
                    &[live_key, endpoint("127.0.0.3").key()],
                    &cancel,
                )
                .unwrap();
            assert_ne!(owner.policy_id().unwrap(), before);
            let error = owner
                .connect(endpoint("127.0.0.2"), &cancel, true)
                .await
                .err()
                .unwrap();
            assert!(error.contains("no longer a member"), "{error}");
            let retained = owner
                .connect(endpoint("127.0.0.1"), &cancel, true)
                .await
                .unwrap();
            assert!(retained.reused);
            assert!(retained.connection.same_transport(&first.connection));
            drop_peer.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while retained.connection.is_live() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let replacement = owner
                .connect(endpoint("127.0.0.1"), &cancel, true)
                .await
                .unwrap();
            assert!(!replacement.reused);
            assert!(replacement.connection.is_live());
            assert!(!replacement.connection.same_transport(&first.connection));
            finish.send(()).unwrap();
            peer.await.unwrap();
        });
    }

    #[test]
    fn orca_adopts_fresh_metrics_and_falls_back_after_expiration() {
        let [a, b] = ["http://127.0.0.1:20004", "http://127.0.0.1:20005"];
        let source = serde_json::json!({
            "endpoints":[a,b],
            "serviceConfig":{"loadBalancingConfig":[{"weighted_round_robin":{
                "blackoutPeriod":"1s","weightExpirationPeriod":"3s"
            }}]}
        })
        .to_string();
        let (_, input) = decode(&source).unwrap();
        let policy = input
            .select(
                &Url::parse(a).unwrap(),
                "fixture.Echo",
                "Send",
                false,
                None,
                Vec::new(),
                uuid::Uuid::from_u128(20004),
            )
            .unwrap();
        let now = Instant::now();
        for (route, qps) in [(a, 1), (b, 3)] {
            // ORCA fields 1 (double CPU utilization) and 3 (varint requests per second).
            let mut bytes = vec![9];
            bytes.extend_from_slice(&0.5f64.to_le_bytes());
            bytes.extend_from_slice(&[24, qps]);
            let mut metadata = tonic::metadata::MetadataMap::new();
            metadata.insert_bin(
                "endpoint-load-metrics-bin",
                tonic::metadata::MetadataValue::from_bytes(&bytes),
            );
            assert_eq!(
                policy.observe_orca(route, orca::Reading::from_metadata(&metadata), now),
                Some("accepted")
            );
            metadata.append_bin(
                "endpoint-load-metrics-bin",
                tonic::metadata::MetadataValue::from_bytes(&bytes),
            );
            assert_eq!(
                policy.observe_orca(route, orca::Reading::from_metadata(&metadata), now),
                Some("malformed")
            );
        }
        let first = |at| policy.routes_at(at)[0].origin().ascii_serialization();
        assert_eq!([first(now), first(now)], [a, b]);
        let fresh = now + Duration::from_secs(1);
        let picks = [first(fresh), first(fresh), first(fresh), first(fresh)];
        assert_eq!(picks.iter().filter(|route| route.as_str() == b).count(), 3);
        let expired = now + Duration::from_secs(3);
        assert_eq!([first(expired), first(expired)], [a, b]);
    }

    #[test]
    fn round_robin_rotates_only_over_eligible_routes_at_their_own_weights() {
        let [a, b, c] = [
            "http://127.0.0.1:20001",
            "http://127.0.0.1:20002",
            "http://127.0.0.1:20003",
        ];
        let primary = Url::parse(a).unwrap();
        let now = Instant::now();
        for (balance, expected) in [
            ("round_robin", &[a, c, a, c][..]),
            ("weighted_round_robin", &[a, a, c, a, a, c][..]),
        ] {
            let source = serde_json::json!({
                "endpoints":[{"url":a,"weight":2},{"url":b,"weight":4},{"url":c,"weight":1}],
                "serviceConfig":{"loadBalancingConfig":[{"outlier_detection":{
                    "childPolicy":[{(balance):{}}],
                    "consecutiveFailureThreshold":1,
                    "maxEjectionPercent":50
                }}]}
            })
            .to_string();
            let (_, input) = decode(&source).unwrap();
            let policy = input
                .select(
                    &primary,
                    "fixture.Echo",
                    "Send",
                    false,
                    None,
                    Vec::new(),
                    uuid::Uuid::from_u128(20001),
                )
                .unwrap();
            assert!(policy.health(b, Health::TransportFailure, now));
            for start in expected {
                let origins: Vec<_> = policy
                    .routes_at(now)
                    .iter()
                    .map(|route| route.origin().ascii_serialization())
                    .collect();
                let expected_order = if *start == a { [a, b, c] } else { [c, a, b] };
                assert_eq!(origins, expected_order, "{balance}");
            }
            let recovered = now + Duration::from_secs(30);
            policy.refresh_outliers(recovered);
            assert!(!policy.ejected(b, recovered));
            let recovered_starts: BTreeSet<_> = (0..7)
                .map(|_| {
                    policy.routes_at(recovered)[0]
                        .origin()
                        .ascii_serialization()
                })
                .collect();
            assert_eq!(
                recovered_starts,
                BTreeSet::from([a.to_owned(), b.to_owned(), c.to_owned()])
            );
        }
    }
}
