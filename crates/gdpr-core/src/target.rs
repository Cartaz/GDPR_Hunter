use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{DomainError, DomainResult};

static DOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$")
        .unwrap_or_else(|e| unreachable!("static domain regex must compile: {e}"))
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub id: i64,
    pub name: String,
    pub domain: Option<String>,
    pub privacy_email: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTargetInput {
    pub name: String,
    pub domain: Option<String>,
    pub privacy_email: Option<String>,
}

pub fn validate_target_input(
    name: &str,
    domain: Option<&str>,
    privacy_email: Option<&str>,
) -> DomainResult<NormalizedTargetInput> {
    let normalized_name = name.trim();
    if normalized_name.is_empty() {
        return Err(DomainError::Validation(
            "Target name cannot be empty".into(),
        ));
    }

    let normalized_domain = domain
        .map(|d| {
            d.trim()
                .to_ascii_lowercase()
                .trim_end_matches('.')
                .to_owned()
        })
        .filter(|d| !d.is_empty());

    if let Some(ref dom) = normalized_domain
        && (dom.len() > 253 || !DOMAIN_RE.is_match(dom))
    {
        return Err(DomainError::Validation(
            "Target domain must be a hostname such as example.com".into(),
        ));
    }

    let normalized_email = privacy_email
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(ToOwned::to_owned);

    if let Some(ref email) = normalized_email {
        let at_count = email.bytes().filter(|&b| b == b'@').count();
        let has_ws = email.chars().any(char::is_whitespace);
        if at_count != 1 || email.starts_with('@') || email.ends_with('@') || has_ws {
            return Err(DomainError::Validation("Privacy email is invalid".into()));
        }
    }

    Ok(NormalizedTargetInput {
        name: normalized_name.to_owned(),
        domain: normalized_domain,
        privacy_email: normalized_email,
    })
}
