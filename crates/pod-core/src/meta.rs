use std::collections::BTreeMap;

use http::{HeaderMap, HeaderName, HeaderValue};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    Http,
    Grpc,
}

// Actor headers are trusted only at a gateway boundary that strips caller-supplied values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    pub user_id: String,
    pub tenant_id: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct RequestMeta {
    pub request_id: String,
    pub trace_id: String,
    pub traceparent: Option<String>,
    pub caller_service: Option<String>,
    pub actor: Option<Actor>,
    pub baggage: BTreeMap<String, String>,
    pub transport: TransportKind,
}

fn value(headers: &HeaderMap, key: &str) -> Option<String> {
    headers
        .get(key)?
        .to_str()
        .ok()
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn valid_traceparent(s: &str) -> bool {
    let parts: Vec<_> = s.split('-').collect();
    parts.len() == 4
        && parts[0] == "00"
        && parts[1].len() == 32
        && parts[2].len() == 16
        && parts[3].len() == 2
        && parts[1..].iter().all(|p| {
            p.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        && parts[1].bytes().any(|b| b != b'0')
        && parts[2].bytes().any(|b| b != b'0')
}

impl RequestMeta {
    pub fn from_metadata(metadata: &tonic::metadata::MetadataMap) -> Self {
        Self::from_headers(&metadata.clone().into_headers(), TransportKind::Grpc)
    }

    pub fn inject_metadata(&self, metadata: &mut tonic::metadata::MetadataMap, service_name: &str) {
        let mut headers = std::mem::take(metadata).into_headers();
        self.inject_headers(&mut headers, service_name);
        *metadata = tonic::metadata::MetadataMap::from_headers(headers);
    }

    pub fn from_headers(headers: &HeaderMap, transport: TransportKind) -> Self {
        let request_id = value(headers, "x-request-id")
            .filter(|v| v.len() <= 128 && v.is_ascii())
            .unwrap_or_else(|| Uuid::now_v7().to_string());
        let incoming_trace = value(headers, "traceparent").filter(|s| valid_traceparent(s));
        let trace_id = incoming_trace
            .as_ref()
            .map(|s| s[3..35].to_owned())
            .unwrap_or_else(|| Uuid::now_v7().simple().to_string());
        let traceparent = incoming_trace.or_else(|| {
            Some(format!(
                "00-{}-{}-01",
                trace_id,
                &Uuid::now_v7().simple().to_string()[16..]
            ))
        });
        let actor = value(headers, "x-actor-id").map(|user_id| Actor {
            user_id,
            tenant_id: value(headers, "x-tenant-id"),
            roles: value(headers, "x-actor-roles")
                .map(|v| {
                    v.split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        });
        let mut baggage = BTreeMap::new();
        for (key, val) in headers {
            let Some(suffix) = key.as_str().strip_prefix("x-baggage-") else {
                continue;
            };
            if baggage.len() >= 16 {
                break;
            }
            if suffix.is_empty()
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                continue;
            }
            if let Ok(v) = val.to_str() {
                if v.len() <= 256 {
                    baggage.insert(suffix.to_owned(), v.to_owned());
                }
            }
        }
        Self {
            request_id,
            trace_id,
            traceparent,
            caller_service: value(headers, "x-caller-service"),
            actor,
            baggage,
            transport,
        }
    }

    pub fn inject_headers(&self, headers: &mut HeaderMap, service_name: &str) {
        fn put(headers: &mut HeaderMap, key: &str, value: &str) {
            if let (Ok(key), Ok(value)) = (
                HeaderName::from_bytes(key.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(key, value);
            }
        }
        put(headers, "x-request-id", &self.request_id);
        if let Some(v) = &self.traceparent {
            put(headers, "traceparent", v);
        }
        put(headers, "x-caller-service", service_name);
        if let Some(actor) = &self.actor {
            put(headers, "x-actor-id", &actor.user_id);
            if let Some(v) = &actor.tenant_id {
                put(headers, "x-tenant-id", v);
            }
            if !actor.roles.is_empty() {
                put(headers, "x-actor-roles", &actor.roles.join(","));
            }
        }
        for (key, value) in &self.baggage {
            put(headers, &format!("x-baggage-{key}"), value);
        }
    }
}
