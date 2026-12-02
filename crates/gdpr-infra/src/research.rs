//! SSRF-hardened bounded public research HTTP client.
//!
//! Enforces:
//! - DNS-pinning via `reqwest::ClientBuilder::resolve_to_addrs` to validated global IPs only
//!   while keeping SNI = original hostname.
//! - Manual redirect loop (`redirect::Policy::none()`) up to `MAX_REDIRECTS = 5`, re-validating
//!   every redirect hop through `NetworkPolicy`.
//! - Global deadline `TIMEOUT_SECONDS = 8` (protects against slowloris trickling) + cooperative
//!   `CancellationToken`.
//! - Streaming response cap `MAX_DOCUMENT_BYTES = 1 MiB` and strict `Content-Type` allowlist.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use gdpr_core::network_policy::{
    DnsResolver, NetworkPolicy, SystemDnsResolver, ValidatedPublicUrl,
};
use reqwest::redirect::Policy;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{InfraError, InfraResult};

pub const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
pub const MAX_REDIRECTS: usize = 5;
pub const RESEARCH_TIMEOUT_SECONDS: u64 = 8;

const ALLOWED_CONTENT_TYPES: &[&str] = &[
    "text/html",
    "text/plain",
    "application/xhtml+xml",
    "application/json",
    "application/rdap+json",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectHop {
    pub source_url: String,
    pub status: u16,
    pub destination_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchDocument {
    pub requested_url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub redirects: Vec<RedirectHop>,
}

#[derive(Debug, Clone)]
pub struct TransportResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait ResearchTransport: Send + Sync {
    fn fetch<'a>(
        &'a self,
        validated: &'a ValidatedPublicUrl,
        remaining: Duration,
        max_bytes: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, InfraResult<TransportResponse>>;
}

/// Real pinned-IP reqwest transport (zero auto-redirects, SNI = validated hostname).
#[derive(Debug, Default)]
pub struct PinnedReqwestTransport;

impl ResearchTransport for PinnedReqwestTransport {
    fn fetch<'a>(
        &'a self,
        validated: &'a ValidatedPublicUrl,
        remaining: Duration,
        max_bytes: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, InfraResult<TransportResponse>> {
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = validated
                .addresses
                .iter()
                .map(|ip| SocketAddr::new(*ip, validated.port))
                .collect();

            let client = reqwest::Client::builder()
                .redirect(Policy::none())
                .connect_timeout(remaining.min(Duration::from_secs(5)))
                .timeout(remaining)
                .user_agent("GDPR-Hunter/2.0")
                .resolve_to_addrs(&validated.hostname, &addrs)
                .build()
                .map_err(|e| InfraError::Research(format!("HTTP client setup failed: {e}")))?;

            let req = client
                .get(&validated.url)
                .header(
                    reqwest::header::ACCEPT,
                    "text/html,text/plain,application/json,application/rdap+json;q=0.9,*/*;q=0.1",
                )
                .send();

            let response = tokio::select! {
                _ = cancel.cancelled() => return Err(InfraError::Cancelled),
                res = tokio::time::timeout(remaining, req) => {
                    res.map_err(|_| InfraError::Research("Research request timed out".into()))?
                       .map_err(|_| InfraError::Research("Research destination could not be reached".into()))?
                }
            };

            let status = response.status().as_u16();
            let mut headers = HashMap::new();
            for (name, val) in response.headers() {
                if let Ok(s) = val.to_str() {
                    headers.insert(name.as_str().to_ascii_lowercase(), s.to_owned());
                }
            }

            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            loop {
                let next_chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(InfraError::Cancelled),
                    chunk = tokio::time::timeout(remaining, stream.next()) => {
                        chunk.map_err(|_| InfraError::Research("Research request timed out".into()))?
                    }
                };
                match next_chunk {
                    Some(Ok(bytes)) => {
                        if body.len().saturating_add(bytes.len()) > max_bytes {
                            return Err(InfraError::Research(
                                "Research response exceeds size limit".into(),
                            ));
                        }
                        body.extend_from_slice(&bytes);
                    }
                    Some(Err(_)) => {
                        return Err(InfraError::Research(
                            "Research response stream interrupted".into(),
                        ));
                    }
                    None => break,
                }
            }

            Ok(TransportResponse {
                status,
                headers,
                body,
            })
        })
    }
}

pub struct ResearchService<R: DnsResolver = SystemDnsResolver> {
    policy: NetworkPolicy<R>,
    transport: Arc<dyn ResearchTransport>,
    timeout: Duration,
}

impl Default for ResearchService<SystemDnsResolver> {
    fn default() -> Self {
        Self::new(NetworkPolicy::default(), Arc::new(PinnedReqwestTransport))
    }
}

impl<R: DnsResolver> ResearchService<R> {
    pub fn new(policy: NetworkPolicy<R>, transport: Arc<dyn ResearchTransport>) -> Self {
        Self {
            policy,
            transport,
            timeout: Duration::from_secs(RESEARCH_TIMEOUT_SECONDS),
        }
    }

    pub async fn fetch_public_document(
        &self,
        url: &str,
        cancel: CancellationToken,
    ) -> InfraResult<ResearchDocument> {
        if cancel.is_cancelled() {
            return Err(InfraError::Cancelled);
        }
        let requested = url.trim().to_owned();
        if requested.is_empty() {
            return Err(InfraError::Research("Research URL is required".into()));
        }

        let deadline = Instant::now() + self.timeout;
        let mut current = requested.clone();
        let mut redirects = Vec::new();

        for _ in 0..=MAX_REDIRECTS {
            if cancel.is_cancelled() {
                return Err(InfraError::Cancelled);
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| InfraError::Research("Research request timed out".into()))?;

            let validated = self
                .policy
                .validate_public_url(&current)
                .map_err(|e| InfraError::Research(e.to_string()))?;

            let response = self
                .transport
                .fetch(&validated, remaining, MAX_DOCUMENT_BYTES, cancel.clone())
                .await?;

            if cancel.is_cancelled() {
                return Err(InfraError::Cancelled);
            }
            if response.body.len() > MAX_DOCUMENT_BYTES {
                return Err(InfraError::Research(
                    "Research response exceeds size limit".into(),
                ));
            }

            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                let Some(location) = response.headers.get("location") else {
                    return Err(InfraError::Research(
                        "Redirect response is missing Location header".into(),
                    ));
                };
                if redirects.len() >= MAX_REDIRECTS {
                    return Err(InfraError::Research(
                        "Research redirect limit exceeded".into(),
                    ));
                }
                let base = Url::parse(&current)
                    .map_err(|_| InfraError::Research("Research URL is malformed".into()))?;
                let next_url = base
                    .join(location)
                    .map_err(|_| InfraError::Research("Redirect Location is malformed".into()))?
                    .to_string();
                redirects.push(RedirectHop {
                    source_url: current,
                    status: response.status,
                    destination_url: next_url.clone(),
                });
                current = next_url;
                continue;
            }

            if !(200..300).contains(&response.status) {
                return Err(InfraError::Research(format!(
                    "Research request failed with HTTP {}",
                    response.status
                )));
            }

            let raw_ct = response
                .headers
                .get("content-type")
                .map(String::as_str)
                .unwrap_or("");
            let content_type = raw_ct
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !ALLOWED_CONTENT_TYPES.contains(&content_type.as_str()) {
                return Err(InfraError::Research(
                    "Research response content type is not allowed".into(),
                ));
            }

            return Ok(ResearchDocument {
                requested_url: requested,
                final_url: current,
                status: response.status,
                content_type,
                body: response.body,
                redirects,
            });
        }

        Err(InfraError::Research(
            "Research redirect limit exceeded".into(),
        ))
    }
}
