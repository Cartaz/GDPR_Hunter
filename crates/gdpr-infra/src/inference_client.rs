//! Bounded, cancellable OpenAI-compatible JSON-only inference client.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures_util::StreamExt;
use gdpr_core::inference::InferenceEndpoint;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{InfraError, InfraResult};

pub const DEFAULT_INFERENCE_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_MAX_INFERENCE_BYTES: usize = 1_048_576;

pub type InferenceFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait InferenceClient: Send + Sync {
    fn destination(&self) -> &str;

    fn complete_json<'a>(
        &'a self,
        model: &'a str,
        system_prompt: &'a str,
        user_prompt: &'a str,
        cancel: CancellationToken,
    ) -> InferenceFuture<'a, InfraResult<Value>>;
}

pub struct HttpInferenceService {
    endpoint: InferenceEndpoint,
    timeout: Duration,
    max_response_bytes: usize,
    client: reqwest::Client,
}

impl HttpInferenceService {
    pub fn new(endpoint: InferenceEndpoint) -> InfraResult<Self> {
        endpoint.validate()?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(DEFAULT_INFERENCE_TIMEOUT_SECS))
            .build()
            .map_err(|e| InfraError::Inference(format!("HTTP client setup failed: {e}")))?;

        Ok(Self {
            endpoint,
            timeout: Duration::from_secs(DEFAULT_INFERENCE_TIMEOUT_SECS),
            max_response_bytes: DEFAULT_MAX_INFERENCE_BYTES,
            client,
        })
    }
}

impl InferenceClient for HttpInferenceService {
    fn destination(&self) -> &str {
        &self.endpoint.url
    }

    fn complete_json<'a>(
        &'a self,
        model: &'a str,
        system_prompt: &'a str,
        user_prompt: &'a str,
        cancel: CancellationToken,
    ) -> InferenceFuture<'a, InfraResult<Value>> {
        Box::pin(async move {
            if model.trim().is_empty() {
                return Err(InfraError::Inference("Inference model is required".into()));
            }
            if system_prompt.trim().is_empty() || user_prompt.trim().is_empty() {
                return Err(InfraError::Inference(
                    "Inference prompts must not be empty".into(),
                ));
            }

            let base = self.endpoint.url.trim_end_matches('/');
            let url = format!("{base}/v1/chat/completions");
            let body = json!({
                "model": model,
                "messages": [
                    {"role": "system", "content": system_prompt},
                    {"role": "user", "content": user_prompt},
                ],
                "stream": false,
                "response_format": {"type": "json_object"},
            });

            let req = self
                .client
                .post(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(reqwest::header::ACCEPT, "application/json")
                .json(&body)
                .send();

            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(InfraError::Cancelled),
                res = tokio::time::timeout(self.timeout, req) => {
                    res.map_err(|_| InfraError::Inference("Inference request timed out".into()))?
                       .map_err(|_| InfraError::Inference("Inference endpoint request failed".into()))?
                }
            };

            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(InfraError::Inference(format!(
                    "Inference server returned HTTP {status}"
                )));
            }

            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if ct != "application/json" && ct != "text/json" {
                return Err(InfraError::Inference(
                    "Inference server returned a non-JSON response".into(),
                ));
            }

            let mut raw = Vec::new();
            let mut stream = resp.bytes_stream();
            loop {
                let next_chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(InfraError::Cancelled),
                    chunk = tokio::time::timeout(self.timeout, stream.next()) => {
                        chunk.map_err(|_| InfraError::Inference("Inference request timed out".into()))?
                    }
                };
                match next_chunk {
                    Some(Ok(bytes)) => {
                        if raw.len().saturating_add(bytes.len()) > self.max_response_bytes {
                            return Err(InfraError::Inference(
                                "Inference response exceeded the configured size limit".into(),
                            ));
                        }
                        raw.extend_from_slice(&bytes);
                    }
                    Some(Err(_)) => {
                        return Err(InfraError::Inference(
                            "Inference endpoint request failed".into(),
                        ));
                    }
                    None => break,
                }
            }

            let envelope: Value = serde_json::from_slice(&raw).map_err(|_| {
                InfraError::Inference("Inference server response is not valid JSON".into())
            })?;
            if !envelope.is_object() {
                return Err(InfraError::Inference(
                    "Inference server response must be a JSON object".into(),
                ));
            }
            let content = envelope
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("message"))
                .and_then(|m| m.get("content"))
                .ok_or_else(|| {
                    InfraError::Inference("Inference response is missing assistant content".into())
                })?
                .as_str()
                .ok_or_else(|| {
                    InfraError::Inference("Inference assistant content must be text".into())
                })?;

            let decoded: Value = serde_json::from_str(content).map_err(|_| {
                InfraError::Inference("Inference assistant content is not valid JSON".into())
            })?;
            if !decoded.is_object() {
                return Err(InfraError::Inference(
                    "Inference assistant JSON must be an object".into(),
                ));
            }
            Ok(decoded)
        })
    }
}
