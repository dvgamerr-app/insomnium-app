use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use prost::Message;
use serde::Deserialize;
use tonic::{
    Status,
    client::Grpc,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
    codegen::http::uri::PathAndQuery,
    metadata::MetadataMap,
    transport::Channel,
};
use url::Url;

const MAX_REPORT: usize = 16 * 1024;
const METADATA_KEY: &str = "endpoint-load-metrics-bin";

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Config {
    enable_oob_load_report: bool,
    oob_reporting_period: String,
    blackout_period: String,
    weight_expiration_period: String,
    weight_update_period: String,
    error_utilization_penalty: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enable_oob_load_report: false,
            oob_reporting_period: "10s".into(),
            blackout_period: "10s".into(),
            weight_expiration_period: "180s".into(),
            weight_update_period: "1s".into(),
            error_utilization_penalty: 1.0,
        }
    }
}

pub(super) struct Policy {
    blackout: Duration,
    expiration: Duration,
    update: Duration,
    penalty: f64,
    oob_interval: Option<Duration>,
    routes: BTreeSet<String>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    endpoints: BTreeMap<String, Sample>,
    updated: Option<Instant>,
    weights: Vec<i64>,
    credits: Vec<i64>,
    usable: Vec<bool>,
    available: Vec<bool>,
    probed: BTreeMap<String, Instant>,
}

struct Sample {
    first: Instant,
    last: Instant,
    weight: f64,
}

type Cache = BTreeMap<String, Arc<Mutex<State>>>;
static CACHE: Mutex<Cache> = Mutex::new(BTreeMap::new());

impl Policy {
    pub(super) fn new(
        config: Config,
        origin: &Url,
        service: &str,
        routes: &[(Url, u16)],
    ) -> Result<Self, String> {
        let oob_interval =
            super::grpc_policy::duration(&config.oob_reporting_period, "oobReportingPeriod", 3600)?;
        if oob_interval < Duration::from_millis(100) {
            return Err("gRPC oobReportingPeriod must be at least 0.1s".into());
        }
        let oob_interval = config.enable_oob_load_report.then_some(oob_interval);
        let blackout = if config.blackout_period == "0s" {
            Duration::ZERO
        } else {
            super::grpc_policy::duration(&config.blackout_period, "blackoutPeriod", 3600)?
        };
        let expiration = super::grpc_policy::duration(
            &config.weight_expiration_period,
            "weightExpirationPeriod",
            3600,
        )?;
        let update =
            super::grpc_policy::duration(&config.weight_update_period, "weightUpdatePeriod", 3600)?;
        let penalty = config.error_utilization_penalty;
        if blackout >= expiration
            || update < Duration::from_millis(100)
            || !penalty.is_finite()
            || !(0.0..=100.0).contains(&penalty)
        {
            return Err("ORCA requires blackoutPeriod below weightExpirationPeriod, weightUpdatePeriod of at least 0.1s and errorUtilizationPenalty from 0 to 100".into());
        }
        let origins: Vec<_> = routes
            .iter()
            .map(|(url, weight)| (url.as_str(), weight))
            .collect();
        if origins.iter().any(|(url, _)| url.len() > 2048)
            || origin.origin().ascii_serialization().len() > 2048
        {
            return Err("ORCA endpoint origins exceed 2048 bytes".into());
        }
        let key = format!(
            "{:?}|{service}|{origins:?}|{blackout:?}|{expiration:?}|{update:?}|{penalty}|{oob_interval:?}",
            origin.origin()
        );
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        if cache.len() == 128 && !cache.contains_key(&key) {
            cache.pop_first();
        }
        let state = cache.entry(key).or_default().clone();
        Ok(Self {
            blackout,
            expiration,
            update,
            penalty,
            oob_interval,
            routes: routes
                .iter()
                .map(|(url, _)| url.origin().ascii_serialization())
                .collect(),
            state,
        })
    }

    pub(super) fn observe(&self, route: &str, reading: Reading, now: Instant) -> &'static str {
        if !self.routes.contains(route) {
            return "unknown-endpoint";
        }
        let Reading::Report(report) = reading else {
            return match reading {
                Reading::Missing => "missing",
                Reading::Malformed => "malformed",
                Reading::Report(_) => unreachable!(),
            };
        };
        let qps = if report.rps_fractional > 0.0 {
            report.rps_fractional
        } else {
            report.rps as f64
        };
        let utilization = if report.application_utilization > 0.0 {
            report.application_utilization
        } else {
            report.cpu_utilization
        };
        if qps <= 0.0 || utilization <= 0.0 {
            return "unusable";
        }
        let weight = qps / (utilization + report.eps / qps * self.penalty);
        if !weight.is_finite() || weight <= 0.0 {
            return "unusable";
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let previous = state.endpoints.get(route);
        if previous.is_some_and(|sample| sample.last > now) {
            return "superseded";
        }
        let first = previous
            .filter(|sample| now.saturating_duration_since(sample.last) < self.expiration)
            .map_or(now, |sample| sample.first);
        state.endpoints.insert(
            route.into(),
            Sample {
                first,
                last: now,
                weight,
            },
        );
        "accepted"
    }

    pub(super) fn uses_oob(&self) -> bool {
        self.oob_interval.is_some()
    }

    pub(super) fn oob_interval(&self) -> Option<Duration> {
        self.oob_interval
    }

    pub(super) fn probes(
        &self,
        routes: &[(Url, u16)],
        available: &[bool],
        now: Instant,
    ) -> Vec<(Url, Duration)> {
        let Some(interval) = self.oob_interval else {
            return Vec::new();
        };
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        routes
            .iter()
            .zip(available)
            .filter_map(|((url, _), available)| {
                let origin = url.origin().ascii_serialization();
                if !available
                    || state
                        .probed
                        .get(&origin)
                        .is_some_and(|last| now.saturating_duration_since(*last) < interval)
                {
                    return None;
                }
                state.probed.insert(origin, now);
                Some((url.clone(), interval))
            })
            .collect()
    }

    pub(super) fn forget(&self, route: &str) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.endpoints.remove(route);
        state.probed.remove(route);
        state.updated = None;
    }

    pub(super) fn pick(
        &self,
        routes: &[(Url, u16)],
        available: &[bool],
        now: Instant,
    ) -> Option<usize> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let samples: Vec<_> = routes
            .iter()
            .zip(available)
            .map(|((route, _), available)| {
                state
                    .endpoints
                    .get(&route.origin().ascii_serialization())
                    .filter(|report| {
                        *available
                            && now.saturating_duration_since(report.first) >= self.blackout
                            && now.saturating_duration_since(report.last) < self.expiration
                    })
                    .map(|report| report.weight)
            })
            .collect();
        let valid = samples.iter().flatten().count();
        if valid < 2 {
            state.updated = None;
            return None;
        }
        let usable: Vec<_> = samples.iter().map(Option::is_some).collect();
        if state.usable != usable
            || state.available != available
            || state
                .updated
                .is_none_or(|last| now.saturating_duration_since(last) >= self.update)
        {
            let max = samples.iter().flatten().copied().fold(0.0, f64::max);
            let average = samples
                .iter()
                .flatten()
                .map(|weight| weight / max)
                .sum::<f64>()
                / valid as f64;
            let weights: Vec<_> = samples
                .into_iter()
                .zip(available)
                .map(|(weight, available)| {
                    if *available {
                        (weight.map_or(average, |weight| weight / max) * 1000.0)
                            .round()
                            .max(1.0) as i64
                    } else {
                        0
                    }
                })
                .collect();
            if state.weights != weights || state.updated.is_none() {
                state.credits = vec![0; routes.len()];
                state.weights = weights;
            }
            state.updated = Some(now);
            state.usable = usable;
            state.available = available.to_vec();
        }
        let State {
            weights, credits, ..
        } = &mut *state;
        for (credit, weight) in credits.iter_mut().zip(weights.iter()) {
            *credit += weight;
        }
        let start = (0..credits.len())
            .filter(|index| weights[*index] > 0)
            .max_by_key(|index| credits[*index])?;
        credits[start] -= weights.iter().sum::<i64>();
        Some(start)
    }
}

#[derive(Default)]
pub(super) enum Reading {
    #[default]
    Missing,
    Malformed,
    Report(Report),
}

impl Reading {
    pub(super) fn from_metadata(metadata: &MetadataMap) -> Self {
        let values = metadata.get_all_bin(METADATA_KEY);
        let mut values = values.iter();
        let Some(value) = values.next() else {
            return Self::Missing;
        };
        if values.next().is_some() || value.as_encoded_bytes().len() > MAX_REPORT.div_ceil(3) * 4 {
            return Self::Malformed;
        }
        match value
            .to_bytes()
            .ok()
            .filter(|bytes| bytes.len() <= MAX_REPORT)
            .and_then(|bytes| Report::decode(bytes).ok())
            .filter(Report::valid)
        {
            Some(report) => Self::Report(report),
            None => Self::Malformed,
        }
    }

    pub(super) fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Missing, reading) | (reading, Self::Missing) => reading,
            _ => Self::Malformed,
        }
    }
}

#[derive(Message)]
pub(super) struct Report {
    #[prost(double, tag = "1")]
    cpu_utilization: f64,
    #[prost(double, tag = "2")]
    mem_utilization: f64,
    #[prost(uint64, tag = "3")]
    rps: u64,
    #[prost(btree_map = "string, double", tag = "4")]
    request_cost: BTreeMap<String, f64>,
    #[prost(btree_map = "string, double", tag = "5")]
    utilization: BTreeMap<String, f64>,
    #[prost(double, tag = "6")]
    rps_fractional: f64,
    #[prost(double, tag = "7")]
    eps: f64,
    #[prost(btree_map = "string, double", tag = "8")]
    named_metrics: BTreeMap<String, f64>,
    #[prost(double, tag = "9")]
    application_utilization: f64,
}

impl Report {
    fn valid(&self) -> bool {
        [
            self.cpu_utilization,
            self.rps_fractional,
            self.eps,
            self.application_utilization,
        ]
        .into_iter()
        .all(|value| value.is_finite() && value >= 0.0)
            && (0.0..=1.0).contains(&self.mem_utilization)
            && self
                .utilization
                .values()
                .all(|value| (0.0..=1.0).contains(value))
            && self
                .request_cost
                .values()
                .all(|value| value.is_finite() && *value >= 0.0)
            && self.named_metrics.values().all(|value| value.is_finite())
    }
}

pub(super) async fn watch(
    channel: Channel,
    interval: Duration,
    mut observe: impl FnMut(Reading),
) -> Result<(), Status> {
    let mut client =
        Grpc::new(super::CheckedChannel(channel, None)).max_decoding_message_size(MAX_REPORT);
    client
        .ready()
        .await
        .map_err(|_| Status::unavailable("ORCA endpoint is unavailable"))?;
    let request = Probe {
        report_interval: Some(prost_types::Duration {
            seconds: interval.as_secs() as i64,
            nanos: interval.subsec_nanos() as i32,
        }),
    };
    let mut stream = client
        .server_streaming(
            tonic::Request::new(request),
            PathAndQuery::from_static("/xds.service.orca.v3.OpenRcaService/StreamCoreMetrics"),
            ProbeCodec,
        )
        .await?
        .into_inner();
    let mut next_sample = tokio::time::Instant::now();
    let mut received = false;
    while let Some(report) = stream.message().await? {
        let now = tokio::time::Instant::now();
        if now >= next_sample {
            next_sample = now + interval / 2;
            received = true;
            observe(if report.valid() {
                Reading::Report(report)
            } else {
                Reading::Malformed
            });
        }
        tokio::task::yield_now().await;
    }
    if !received {
        observe(Reading::Missing);
    }
    Ok(())
}

#[derive(Message)]
struct Probe {
    #[prost(message, optional, tag = "1")]
    report_interval: Option<prost_types::Duration>,
}

struct ProbeCodec;

impl Codec for ProbeCodec {
    type Encode = Probe;
    type Decode = Report;
    type Encoder = Self;
    type Decoder = Self;

    fn encoder(&mut self) -> Self {
        Self
    }
    fn decoder(&mut self) -> Self {
        Self
    }
}

impl Encoder for ProbeCodec {
    type Item = Probe;
    type Error = Status;

    fn encode(&mut self, request: Probe, buffer: &mut EncodeBuf<'_>) -> Result<(), Status> {
        request
            .encode(buffer)
            .map_err(|_| Status::internal("Could not encode ORCA probe"))
    }
}

impl Decoder for ProbeCodec {
    type Item = Report;
    type Error = Status;

    fn decode(&mut self, buffer: &mut DecodeBuf<'_>) -> Result<Option<Report>, Status> {
        Report::decode(buffer)
            .map(Some)
            .map_err(|_| Status::data_loss("Malformed ORCA protobuf"))
    }
}
