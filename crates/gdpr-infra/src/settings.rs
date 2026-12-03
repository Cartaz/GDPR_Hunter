use std::fs;
use std::path::{Path, PathBuf};

use gdpr_core::inference::{InferenceEndpoint, InferenceLocation};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use suite_platform::{atomic_write_text, ensure_dir_0700};
use tracing::warn;

use crate::InfraResult;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    pub window_width: u32,
    pub window_height: u32,
    pub inference_endpoint: String,
    pub inference_location: String,
    pub inference_model: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            window_width: 1280,
            window_height: 820,
            inference_endpoint: "http://127.0.0.1:8080".to_owned(),
            inference_location: "LOCAL_PROCESS".to_owned(),
            inference_model: "default".to_owned(),
        }
    }
}

impl AppSettings {
    /// Returns a validated `InferenceEndpoint`, falling back to local defaults if invalid.
    pub fn validated_inference_endpoint(&mut self) -> InferenceEndpoint {
        let parsed_loc = self.inference_location.parse::<InferenceLocation>().ok();
        if let Some(loc) = parsed_loc {
            let ep = InferenceEndpoint::new(self.inference_endpoint.clone(), loc);
            if ep.validate().is_ok() {
                return ep;
            }
        }
        warn!("Invalid inference settings; using local defaults");
        let defaults = Self::default();
        self.inference_endpoint = defaults.inference_endpoint.clone();
        self.inference_location = defaults.inference_location.clone();
        InferenceEndpoint::new(defaults.inference_endpoint, InferenceLocation::LocalProcess)
    }
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads settings, recovering safely per-field on missing or malformed JSON.
    pub fn load(&self) -> AppSettings {
        let defaults = AppSettings::default();
        if !self.path.exists() {
            return defaults;
        }
        let Ok(raw) = fs::read_to_string(&self.path) else {
            warn!("Could not read settings file; using defaults");
            return defaults;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
            warn!("Malformed settings file; using defaults");
            return defaults;
        };

        AppSettings {
            window_width: bounded_u32(map.get("window_width"), defaults.window_width, 960, 3840),
            window_height: bounded_u32(map.get("window_height"), defaults.window_height, 700, 2160),
            inference_endpoint: non_empty_str(
                map.get("inference_endpoint"),
                &defaults.inference_endpoint,
            ),
            inference_location: choice_str(
                map.get("inference_location"),
                &defaults.inference_location,
                &["LOCAL_PROCESS", "USER_APPROVED_LAN", "REMOTE"],
            ),
            inference_model: non_empty_str(map.get("inference_model"), &defaults.inference_model),
        }
    }

    /// Saves settings atomically with `0600` permissions.
    pub fn save(&self, settings: &AppSettings) -> InfraResult<()> {
        if let Some(parent) = self.path.parent() {
            ensure_dir_0700(parent)?;
        }
        let json = serde_json::to_string_pretty(settings)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write_text(&self.path, &json)?;
        Ok(())
    }
}

fn bounded_u32(val: Option<&Value>, default: u32, min: u32, max: u32) -> u32 {
    let Some(v) = val else { return default };
    if v.is_boolean() {
        return default;
    }
    let Some(n) = v.as_i64() else { return default };
    if n < 0 {
        return min;
    }
    (n as u64).clamp(min as u64, max as u64) as u32
}

fn non_empty_str(val: Option<&Value>, default: &str) -> String {
    match val.and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.to_owned(),
        _ => default.to_owned(),
    }
}

fn choice_str(val: Option<&Value>, default: &str, allowed: &[&str]) -> String {
    match val.and_then(Value::as_str) {
        Some(s) if allowed.contains(&s) => s.to_owned(),
        _ => default.to_owned(),
    }
}
