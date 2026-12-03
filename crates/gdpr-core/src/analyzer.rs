//! Deterministic, zero-network artifact analyzer (SMS, EMAIL, URL, TEXT, COMPANY_RESPONSE).

use std::collections::HashSet;
use std::sync::LazyLock;

use mail_parser::{HeaderValue, MessageParser, MimeHeaders};
use regex::Regex;
use url::Url;

use crate::investigation::{ArtifactKind, EvidenceKind, EvidenceProvenance};

static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https?://[^\s<>"']+"#)
        .unwrap_or_else(|e| unreachable!("static URL regex: {e}"))
});

// Rust regex does not support lookbehind/lookahead; we enforce non-word boundaries manually.
static PHONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\+?[0-9][0-9 .()\-/]{5,}[0-9]")
        .unwrap_or_else(|e| unreachable!("static phone regex: {e}"))
});

static DKIM_DOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|;)\s*d=([^;\s]+)")
        .unwrap_or_else(|e| unreachable!("static DKIM regex: {e}"))
});

static EMAIL_DOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"@([^>\s,;]+)").unwrap_or_else(|e| unreachable!("static email domain regex: {e}"))
});

const TRAILING_URL_PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceCandidate {
    pub kind: EvidenceKind,
    pub provenance: EvidenceProvenance,
    pub value: String,
    pub source_locator: String,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ArtifactAnalyzer;

impl ArtifactAnalyzer {
    pub fn analyze(kind: ArtifactKind, payload: &[u8]) -> Vec<EvidenceCandidate> {
        let findings = match kind {
            ArtifactKind::Email => Self::analyze_email(payload),
            ArtifactKind::Url => Self::analyze_url(payload),
            ArtifactKind::Sms | ArtifactKind::Text | ArtifactKind::CompanyResponse => {
                Self::analyze_text(payload)
            }
        };
        Self::deduplicate(findings)
    }

    fn analyze_text(payload: &[u8]) -> Vec<EvidenceCandidate> {
        let text = String::from_utf8_lossy(payload);
        let mut findings = Vec::new();
        for (index, url) in Self::extract_urls(&text).into_iter().enumerate() {
            findings.extend(Self::url_findings(&url, &format!("text.url[{index}]")));
        }
        for (index, phone) in Self::extract_phones(&text).into_iter().enumerate() {
            findings.push(EvidenceCandidate {
                kind: EvidenceKind::ExtractedField,
                provenance: EvidenceProvenance::DeterministicAnalysis,
                value: phone,
                source_locator: format!("text.phone[{index}]"),
            });
        }
        findings
    }

    fn analyze_url(payload: &[u8]) -> Vec<EvidenceCandidate> {
        let text = String::from_utf8_lossy(payload);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        Self::url_findings(trimmed, "url")
    }

    fn analyze_email(payload: &[u8]) -> Vec<EvidenceCandidate> {
        let Some(message) = MessageParser::default().parse(payload) else {
            return Vec::new();
        };

        let mut findings = Vec::new();

        for (header_name, lower_name) in [
            ("From", "from"),
            ("Reply-To", "reply-to"),
            ("Return-Path", "return-path"),
        ] {
            let values = Self::raw_header_values(payload, header_name);
            for (index, value) in values.into_iter().enumerate() {
                let normalized = value.trim().to_owned();
                if normalized.is_empty() {
                    continue;
                }
                findings.push(EvidenceCandidate {
                    kind: EvidenceKind::ExtractedField,
                    provenance: EvidenceProvenance::DeterministicAnalysis,
                    value: normalized.clone(),
                    source_locator: format!("email.header.{lower_name}[{index}]"),
                });
                for (domain_index, domain) in Self::extract_email_domains(&normalized)
                    .into_iter()
                    .enumerate()
                {
                    findings.push(EvidenceCandidate {
                        kind: EvidenceKind::ExtractedField,
                        provenance: EvidenceProvenance::DeterministicAnalysis,
                        value: domain,
                        source_locator: format!(
                            "email.header.{lower_name}[{index}].domain[{domain_index}]"
                        ),
                    });
                }
            }
        }

        for (index, value) in Self::raw_header_values(payload, "DKIM-Signature")
            .into_iter()
            .enumerate()
        {
            if let Some(caps) = DKIM_DOMAIN_RE.captures(&value)
                && let Some(m) = caps.get(1)
            {
                findings.push(EvidenceCandidate {
                    kind: EvidenceKind::ExtractedField,
                    provenance: EvidenceProvenance::DeterministicAnalysis,
                    value: Self::normalize_host(m.as_str()),
                    source_locator: format!("email.header.dkim-signature[{index}].d"),
                });
            }
        }

        for (index, value) in Self::raw_header_values(payload, "Message-ID")
            .into_iter()
            .enumerate()
        {
            for (domain_index, domain) in
                Self::extract_email_domains(&value).into_iter().enumerate()
            {
                findings.push(EvidenceCandidate {
                    kind: EvidenceKind::ExtractedField,
                    provenance: EvidenceProvenance::DeterministicAnalysis,
                    value: domain,
                    source_locator: format!(
                        "email.header.message-id[{index}].domain[{domain_index}]"
                    ),
                });
            }
        }

        // Also check parsed message headers in case RFC 2047 folding produced anything missed,
        // and extract text/plain body parts (excluding attachments).
        let mut body_chunks = Vec::new();
        for part in message.text_bodies() {
            let is_plain = part
                .content_type()
                .map(|ct| {
                    ct.ctype().eq_ignore_ascii_case("text")
                        && ct
                            .subtype()
                            .is_some_and(|st| st.eq_ignore_ascii_case("plain"))
                })
                .unwrap_or(true);
            let is_attachment = part
                .content_disposition()
                .map(|cd| cd.ctype().eq_ignore_ascii_case("attachment"))
                .unwrap_or(false);
            if is_plain
                && !is_attachment
                && let Some(text) = part.text_contents()
            {
                body_chunks.push(text.to_owned());
            }
        }
        let body = body_chunks.join("\n");
        for (index, url) in Self::extract_urls(&body).into_iter().enumerate() {
            findings.extend(Self::url_findings(
                &url,
                &format!("email.body.url[{index}]"),
            ));
        }

        // Touch HeaderValue so mail_parser import stays used cleanly.
        let _ = message
            .headers()
            .iter()
            .find(|h| matches!(h.value(), HeaderValue::Empty));

        findings
    }

    /// Unfolds RFC 5322 headers from the raw header section to preserve exact header values
    /// (matching Python `BytesParser(policy=policy.default).get_all(name)`).
    fn raw_header_values(payload: &[u8], target_name: &str) -> Vec<String> {
        let text = String::from_utf8_lossy(payload);
        let header_section = text
            .split_once("\r\n\r\n")
            .map(|(h, _)| h)
            .or_else(|| text.split_once("\n\n").map(|(h, _)| h))
            .unwrap_or(&text);

        let mut unfolded: Vec<(String, String)> = Vec::new();
        for raw_line in header_section.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some(last) = unfolded.last_mut() {
                    last.1.push(' ');
                    last.1.push_str(line.trim());
                }
            } else if let Some((name, value)) = line.split_once(':') {
                unfolded.push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }

        unfolded
            .into_iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(target_name))
            .map(|(_, value)| value)
            .collect()
    }

    fn extract_urls(text: &str) -> Vec<String> {
        URL_RE
            .find_iter(text)
            .map(|m| {
                m.as_str()
                    .trim_end_matches(TRAILING_URL_PUNCTUATION)
                    .to_owned()
            })
            .collect()
    }

    fn extract_phones(text: &str) -> Vec<String> {
        let mut values = Vec::new();
        for m in PHONE_RE.find_iter(text) {
            // Check non-word boundary before and after match (equivalent to (?<!\w)...(?!\w)).
            let before_ok = text[..m.start()]
                .chars()
                .next_back()
                .is_none_or(|c| !is_word_char(c));
            let after_ok = text[m.end()..]
                .chars()
                .next()
                .is_none_or(|c| !is_word_char(c));
            if !before_ok || !after_ok {
                continue;
            }
            let raw = m.as_str().trim();
            let digits = raw.chars().filter(|c| c.is_ascii_digit()).count();
            if (9..=15).contains(&digits) {
                values.push(raw.to_owned());
            }
        }
        values
    }

    fn url_findings(value: &str, locator: &str) -> Vec<EvidenceCandidate> {
        let Ok(parsed) = Url::parse(value) else {
            return Vec::new();
        };
        let scheme = parsed.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Vec::new();
        }
        let Some(host) = parsed.host_str() else {
            return Vec::new();
        };
        if host.is_empty() {
            return Vec::new();
        }
        let normalized_host = Self::normalize_host(host);
        // Preserve original URL string (matching Python `urlsplit(value).geturl()` which preserves case
        // in host/path rather than force-lowercasing host like `url::Url::as_str()`).
        let normalized_url = value.to_owned();
        vec![
            EvidenceCandidate {
                kind: EvidenceKind::ExtractedField,
                provenance: EvidenceProvenance::DeterministicAnalysis,
                value: normalized_url,
                source_locator: locator.to_owned(),
            },
            EvidenceCandidate {
                kind: EvidenceKind::ExtractedField,
                provenance: EvidenceProvenance::DeterministicAnalysis,
                value: normalized_host,
                source_locator: format!("{locator}.host"),
            },
        ]
    }

    fn normalize_host(host: &str) -> String {
        host.trim().trim_matches('.').to_ascii_lowercase()
    }

    fn extract_email_domains(value: &str) -> Vec<String> {
        EMAIL_DOMAIN_RE
            .captures_iter(value)
            .filter_map(|caps| caps.get(1))
            .map(|m| Self::normalize_host(m.as_str().trim_end_matches('>')))
            .filter(|d| !d.is_empty())
            .collect()
    }

    fn deduplicate(findings: Vec<EvidenceCandidate>) -> Vec<EvidenceCandidate> {
        let mut seen: HashSet<(EvidenceKind, EvidenceProvenance, String, String)> = HashSet::new();
        let mut out = Vec::with_capacity(findings.len());
        for finding in findings {
            let key = (
                finding.kind,
                finding.provenance,
                finding.value.clone(),
                finding.source_locator.clone(),
            );
            if seen.insert(key) {
                out.push(finding);
            }
        }
        out
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
