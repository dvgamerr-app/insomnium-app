use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::{Map, Value};

use super::ServiceConfig;

const MAX_RECORDS: usize = 32;
const MAX_BYTES: usize = 65_535;
const MAX_CHOICES: usize = 32;
const MAX_CRITERIA: usize = 64;
const PREFIX: &str = "grpc_config=";

pub(super) enum Selection {
    NoRecord,
    NoMatch,
    Config(ServiceConfig),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    #[serde(default)]
    client_language: Vec<String>,
    #[serde(default)]
    client_hostname: Vec<String>,
    #[serde(default, deserialize_with = "percentage")]
    percentage: Option<u8>,
    #[serde(deserialize_with = "unique_config")]
    service_config: Map<String, Value>,
}

fn percentage<'de, D: Deserializer<'de>>(value: D) -> Result<Option<u8>, D::Error> {
    u8::deserialize(value).map(Some)
}

fn unique_config<'de, D: Deserializer<'de>>(value: D) -> Result<Map<String, Value>, D::Error> {
    struct Config;
    impl<'de> Visitor<'de> for Config {
        type Value = Map<String, Value>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a DNS service config with unique option names")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
            let mut map = Map::new();
            while let Some((key, value)) = entries.next_entry()? {
                if map.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom(
                        "Repeated DNS service config option",
                    ));
                }
            }
            Ok(map)
        }
    }
    value.deserialize_map(Config)
}

pub(super) fn select(
    records: &[String],
    hostname: Option<&str>,
    bucket: u8,
) -> Result<Selection, ()> {
    if records.len() > MAX_RECORDS
        || records
            .iter()
            .fold(0usize, |size, record| size.saturating_add(record.len()))
            > MAX_BYTES
        || bucket >= 100
    {
        return Err(());
    }
    let mut configs = records.iter().filter_map(|text| text.strip_prefix(PREFIX));
    let Some(text) = configs.next() else {
        return Ok(Selection::NoRecord);
    };
    if !text.is_ascii() || configs.next().is_some() {
        return Err(());
    }
    let choices: Vec<Choice> = serde_json::from_str(text).map_err(|_| ())?;
    if choices.is_empty() || choices.len() > MAX_CHOICES {
        return Err(());
    }
    if choices.iter().any(|choice| {
        choice.percentage.is_some_and(|limit| limit > 100)
            || !valid_criteria(&choice.client_language)
            || !valid_criteria(&choice.client_hostname)
    }) {
        return Err(());
    }
    let Some(choice) = choices.into_iter().find(|choice| {
        (choice.client_language.is_empty()
            || choice
                .client_language
                .iter()
                .any(|name| name.eq_ignore_ascii_case("rust")))
            && (choice.client_hostname.is_empty()
                || hostname
                    .is_some_and(|host| choice.client_hostname.iter().any(|name| name == host)))
            && choice.percentage.is_none_or(|limit| bucket < limit)
    }) else {
        return Ok(Selection::NoMatch);
    };
    supported_config(choice.service_config).map(Selection::Config)
}

fn valid_criteria(criteria: &[String]) -> bool {
    criteria.len() <= MAX_CRITERIA
        && criteria.iter().all(|name| {
            !name.is_empty()
                && name.len() <= 253
                && !name.bytes().any(|byte| byte.is_ascii_control())
        })
}

fn supported_config(mut config: Map<String, Value>) -> Result<ServiceConfig, ()> {
    // DNS may control RPC policy, but destination and credential settings stay local.
    if config.keys().any(|key| {
        matches!(
            key.as_str(),
            "endpoints"
                | "target"
                | "address"
                | "headers"
                | "authorization"
                | "auth"
                | "proxy"
                | "network"
                | "tls"
                | "reflection"
                | "files"
        )
    }) {
        return Err(());
    }
    if let Some(legacy) = config.remove("loadBalancingPolicy")
        && !config.contains_key("loadBalancingConfig")
    {
        let name = legacy.as_str().ok_or(())?;
        if !matches!(name, "pick_first" | "round_robin" | "weighted_round_robin") {
            return Err(());
        }
        config.insert(
            "loadBalancingConfig".into(),
            serde_json::json!([{(name): {}}]),
        );
    }
    config.retain(|key, _| {
        matches!(
            key.as_str(),
            "loadBalancingConfig" | "methodConfig" | "retryThrottling"
        )
    });
    serde_json::from_value(Value::Object(config)).map_err(|_| ())
}
