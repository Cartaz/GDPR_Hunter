//! SSRF-safe public URL validation and DNS resolution policy.
//!
//! Enforces HTTP/HTTPS only, ports 80/443 only, zero embedded credentials, IDNA hostname
//! normalization, and rejects any non-global IP (loopback, RFC1918, link-local, ULA,
//! CGNAT 100.64.0.0/10, documentation/benchmark/multicast, and IPv4-mapped IPv6).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

use url::Url;

use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPublicUrl {
    pub url: String,
    pub scheme: String,
    pub hostname: String,
    pub port: u16,
    pub request_target: String,
    pub addresses: Vec<IpAddr>,
}

pub trait DnsResolver: Send + Sync {
    fn resolve(&self, hostname: &str, port: u16) -> Result<Vec<IpAddr>, String>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDnsResolver;

impl DnsResolver for SystemDnsResolver {
    fn resolve(&self, hostname: &str, port: u16) -> Result<Vec<IpAddr>, String> {
        let iter = (hostname, port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?;
        Ok(iter.map(|sock| sock.ip()).collect())
    }
}

pub struct NetworkPolicy<R: DnsResolver = SystemDnsResolver> {
    resolver: R,
}

impl Default for NetworkPolicy<SystemDnsResolver> {
    fn default() -> Self {
        Self::new(SystemDnsResolver)
    }
}

impl<R: DnsResolver> NetworkPolicy<R> {
    pub fn new(resolver: R) -> Self {
        Self { resolver }
    }

    pub fn validate_public_url(&self, url: &str) -> DomainResult<ValidatedPublicUrl> {
        let normalized = url.trim();
        if normalized.is_empty() || normalized.contains('\\') {
            return Err(DomainError::NetworkPolicy(
                "Research URL is malformed".into(),
            ));
        }

        // Check scheme before Url::parse to emit crisp error messages matching Python.
        if let Some((raw_scheme, _)) = normalized.split_once(':') {
            let lower = raw_scheme.to_ascii_lowercase();
            if lower != "http" && lower != "https" {
                return Err(DomainError::NetworkPolicy(
                    "Only HTTP and HTTPS research URLs are allowed".into(),
                ));
            }
        }

        // Reject explicit non-standard port even when matching default vs mismatched
        // (e.g. `https://example.test:80/` or `http://example.test:443/`).
        let explicit_port = extract_explicit_port(normalized)?;

        let parsed = Url::parse(normalized)
            .map_err(|_| DomainError::NetworkPolicy("Research URL is malformed".into()))?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(DomainError::NetworkPolicy(
                "Only HTTP and HTTPS research URLs are allowed".into(),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(DomainError::NetworkPolicy(
                "Embedded URL credentials are not allowed".into(),
            ));
        }
        let raw_host = parsed
            .host_str()
            .ok_or_else(|| DomainError::NetworkPolicy("Research URL requires a hostname".into()))?;
        let hostname = normalize_hostname(raw_host)?;

        let expected_port: u16 = if scheme == "https" { 443 } else { 80 };
        let port = explicit_port
            .or_else(|| parsed.port())
            .unwrap_or(expected_port);
        if port != expected_port {
            return Err(DomainError::NetworkPolicy(
                "Research URL uses a disallowed port".into(),
            ));
        }

        let addresses = self.resolve_public_host(&hostname, port)?;
        let mut request_target = if parsed.path().is_empty() {
            "/".to_owned()
        } else {
            parsed.path().to_owned()
        };
        if let Some(query) = parsed.query() {
            request_target.push('?');
            request_target.push_str(query);
        }

        Ok(ValidatedPublicUrl {
            url: normalized.to_owned(),
            scheme,
            hostname,
            port,
            request_target,
            addresses,
        })
    }

    pub fn resolve_public_host(&self, hostname: &str, port: u16) -> DomainResult<Vec<IpAddr>> {
        let normalized = normalize_hostname(hostname)?;
        let unbracketed = normalized.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            require_public_ip(ip)?;
            return Ok(vec![ip]);
        }

        let resolved = self.resolver.resolve(&normalized, port).map_err(|_| {
            DomainError::NetworkPolicy("Research host could not be resolved".into())
        })?;

        let mut addresses = Vec::new();
        for ip in resolved {
            require_public_ip(ip)?;
            if !addresses.contains(&ip) {
                addresses.push(ip);
            }
        }
        if addresses.is_empty() {
            return Err(DomainError::NetworkPolicy(
                "Research host has no usable public addresses".into(),
            ));
        }
        Ok(addresses)
    }
}

fn extract_explicit_port(url: &str) -> DomainResult<Option<u16>> {
    let Some((_, rest)) = url.split_once("://") else {
        return Ok(None);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let port_str = if hostport.starts_with('[') {
        hostport.split_once("]:").map(|(_, p)| p)
    } else {
        hostport.split_once(':').map(|(_, p)| p)
    };
    match port_str {
        None | Some("") => Ok(None),
        Some(p) => p.parse::<u16>().map(Some).map_err(|_| {
            DomainError::NetworkPolicy("Research URL contains an invalid port".into())
        }),
    }
}

pub fn normalize_hostname(hostname: &str) -> DomainResult<String> {
    let trimmed = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(DomainError::NetworkPolicy(
            "Research hostname is malformed".into(),
        ));
    }
    let unbracketed = trimmed.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.parse::<IpAddr>().is_ok() {
        return Ok(unbracketed.to_owned());
    }
    idna::domain_to_ascii_strict(&trimmed)
        .map_err(|_| DomainError::NetworkPolicy("Research hostname is malformed".into()))
}

pub fn require_public_ip(ip: IpAddr) -> DomainResult<()> {
    if !is_global_ip(ip) {
        return Err(DomainError::NetworkPolicy(
            "Research destination resolves to a non-public address".into(),
        ));
    }
    Ok(())
}

/// Strictly checks whether an IP address is globally routable (matching Python `ip.is_global`),
/// explicitly rejecting IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1`), CGNAT `100.64.0.0/10`,
/// RFC1918, loopback, link-local, ULA, documentation, benchmarking, multicast, and reserved ranges.
pub fn is_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_ipv4(v4),
        IpAddr::V6(v6) => is_global_ipv6(v6),
    }
}

fn is_global_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
    {
        return false;
    }
    // 0.0.0.0/8 ("This network")
    if a == 0 {
        return false;
    }
    // 100.64.0.0/10 Shared Address Space (CGNAT, RFC 6598)
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    // 192.0.0.0/24 IETF Protocol Assignments
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 198.18.0.0/15 Benchmarking
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 240.0.0.0/4 Reserved for future use
    if a >= 240 {
        return false;
    }
    true
}

fn is_global_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_global_ipv4(mapped);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg = ip.segments();
    // Unique local fc00::/7
    if (seg[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Link-local unicast fe80::/10
    if (seg[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Site-local deprecated fec0::/10
    if (seg[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Documentation 2001:db8::/32
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return false;
    }
    // 64:ff9b::/96 and 64:ff9b:1::/48 NAT64
    if seg[0] == 0x0064 && seg[1] == 0xff9b {
        return false;
    }
    // Discard-Only 100::/64
    if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
        return false;
    }
    true
}
