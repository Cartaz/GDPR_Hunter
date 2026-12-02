use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IdentifierKind {
    FullName,
    Email,
    Phone,
    Address,
    Username,
    ProfileUrl,
    Custom,
}

impl IdentifierKind {
    pub const ALL: [Self; 7] = [
        Self::Email,
        Self::Phone,
        Self::Address,
        Self::Username,
        Self::ProfileUrl,
        Self::FullName,
        Self::Custom,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FullName => "FULL_NAME",
            Self::Email => "EMAIL",
            Self::Phone => "PHONE",
            Self::Address => "ADDRESS",
            Self::Username => "USERNAME",
            Self::ProfileUrl => "PROFILE_URL",
            Self::Custom => "CUSTOM",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::FullName => "Full name",
            Self::Email => "Email",
            Self::Phone => "Phone",
            Self::Address => "Address",
            Self::Username => "Username",
            Self::ProfileUrl => "Profile URL",
            Self::Custom => "Custom",
        }
    }

    /// Title-cased label matching Python `kind.value.replace("_", " ").title()`.
    pub const fn title_case_label(self) -> &'static str {
        match self {
            Self::FullName => "Full Name",
            Self::Email => "Email",
            Self::Phone => "Phone",
            Self::Address => "Address",
            Self::Username => "Username",
            Self::ProfileUrl => "Profile Url",
            Self::Custom => "Custom",
        }
    }
}

impl fmt::Display for IdentifierKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}

impl FromStr for IdentifierKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "FULL_NAME" => Ok(Self::FullName),
            "EMAIL" => Ok(Self::Email),
            "PHONE" => Ok(Self::Phone),
            "ADDRESS" => Ok(Self::Address),
            "USERNAME" => Ok(Self::Username),
            "PROFILE_URL" => Ok(Self::ProfileUrl),
            "CUSTOM" => Ok(Self::Custom),
            _ => Err(DomainError::Validation(
                "Unsupported identifier kind".into(),
            )),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identifier {
    pub id: i64,
    pub kind: IdentifierKind,
    pub value: String,
    pub label: Option<String>,
    pub active: bool,
}

impl fmt::Debug for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identifier")
            .field("id", &self.id)
            .field("kind", &self.kind.as_str())
            .field("value", &"<redacted>")
            .field("label", &self.label.as_ref().map(|_| "<redacted>"))
            .field("active", &self.active)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: i64,
    pub display_name: Option<String>,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("id", &self.id)
            .field(
                "display_name",
                &self.display_name.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Validates and resolves explicitly selected identifier IDs in ascending ID order.
pub fn select_identifiers_for_disclosure(
    available: &[Identifier],
    identifier_ids: &[i64],
) -> DomainResult<Vec<Identifier>> {
    let mut unique = BTreeSet::new();
    for &id in identifier_ids {
        if id <= 0 {
            return Err(DomainError::Validation(
                "Identifier disclosure ids must be positive integers".into(),
            ));
        }
        if !unique.insert(id) {
            return Err(DomainError::Validation(
                "Identifier disclosure selection contains duplicates".into(),
            ));
        }
    }

    let by_id: HashMap<i64, &Identifier> = available.iter().map(|item| (item.id, item)).collect();
    let mut selected = Vec::with_capacity(unique.len());
    for id in unique {
        let Some(identifier) = by_id.get(&id).copied() else {
            return Err(DomainError::Validation(
                "Selected identifier does not belong to the local identity".into(),
            ));
        };
        if !identifier.active {
            return Err(DomainError::Validation(
                "Selected identifier is inactive".into(),
            ));
        }
        selected.push(identifier.clone());
    }
    Ok(selected)
}

/// Normalizes an identifier value and optional label.
pub fn normalize_identifier_input(
    value: &str,
    label: Option<&str>,
) -> DomainResult<(String, Option<String>)> {
    let normalized_value = value.trim();
    if normalized_value.is_empty() {
        return Err(DomainError::Validation(
            "Identifier value cannot be empty".into(),
        ));
    }
    let normalized_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Ok((normalized_value.to_owned(), normalized_label))
}
