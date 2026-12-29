pub mod acl_local;
pub mod online;

use crate::credentials::sanitize_url_or_query;
use crate::models::{
    CandidateVersion, CredentialState, EvidenceRecord, ProviderAttemptStatus,
};
use anyhow::{anyhow, Result};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

pub const ADAPTER_VERSION: &str = "v2.6";

#[derive(Debug, Clone)]
pub struct ProviderCallOutcome {
    pub provider: String,
    pub operation: String,
    pub sanitized_query: String,
    pub status: ProviderAttemptStatus,
    pub http_status: Option<u16>,
    pub candidates: Vec<CandidateVersion>,
    pub evidence: Vec<EvidenceRecord>,
    pub from_cache: bool,
    pub elapsed_ms: u64,
    pub error_detail: Option<String>,
}

impl ProviderCallOutcome {
    pub fn skipped(provider: &str, operation: &str, query: &str, status: ProviderAttemptStatus, reason: &str) -> Self {
        Self {
            provider: provider.to_string(),
            operation: operation.to_string(),
            sanitized_query: sanitize_url_or_query(query),
            status,
            http_status: None,
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 0,
            error_detail: Some(reason.to_string()),
        }
    }
}

/// Allowed outbound domains for BibTrace academic metadata adapters (Anti-SSRF allowlist, Sec 9.3, A14).
const ALLOWED_HOSTS: &[&str] = &[
    "api.crossref.org",
    "data.crossref.org",
    "api.datacite.org",
    "data.datacite.org",
    "citation.crosscite.org",
    "doi.org",
    "dx.doi.org",
    "dblp.org",
    "api.openalex.org",
    "export.arxiv.org",
    "api.semanticscholar.org",
    "ieeexploreapi.ieee.org",
    "aclanthology.org",
    "openlibrary.org",
    "www.ebi.ac.uk",
];

/// Validates outbound URLs against SSRF, private IPs, loopback, non-HTTPS schemes, and untrusted hosts.
pub fn validate_outbound_url(raw_url: &str) -> Result<Url> {
    let parsed = Url::parse(raw_url).map_err(|e| anyhow!("Invalid URL: {}", e))?;
    if parsed.scheme() != "https" {
        return Err(anyhow!(
            "SSRF_BLOCKED: Non-HTTPS scheme '{}' is forbidden",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("SSRF_BLOCKED: Missing URL host"))?
        .to_ascii_lowercase();

    if host == "localhost" || host.ends_with(".local") || host.ends_with(".internal") {
        return Err(anyhow!("SSRF_BLOCKED: Local/internal host '{}' rejected", host));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private_or_loopback_ip(&ip) {
            return Err(anyhow!("SSRF_BLOCKED: Private/loopback IP '{}' rejected", ip));
        }
    }

    if !ALLOWED_HOSTS.iter().any(|&allowed| host == allowed) {
        return Err(anyhow!(
            "SSRF_BLOCKED: Host '{}' is not in BibTrace provider allowlist",
            host
        ));
    }

    Ok(parsed)
}

pub fn is_private_or_loopback_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.octets()[0] == 0
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || ((v6.segments()[0] & 0xfe00) == 0xfc00) // Unique local fc00::/7
                || ((v6.segments()[0] & 0xffc0) == 0xfe80) // Link-local fe80::/10
        }
    }
}

/// Validates record URLs included in reports: refuses `javascript:`, `data:`, `file:`, or internal IPs (A14).
pub fn sanitize_report_record_url(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".local") || host.ends_with(".internal") {
        return None;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private_or_loopback_ip(&ip) {
            return None;
        }
    }
    Some(parsed.to_string())
}

/// Per-provider asynchronous spacing rate limiter (e.g., arXiv single-connection >= 3.1s spacing).
pub struct ProviderRateLimiters {
    gates: BTreeMap<String, (Duration, Arc<Mutex<Option<Instant>>>)>,
}

impl Default for ProviderRateLimiters {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRateLimiters {
    pub fn new() -> Self {
        let mut gates = BTreeMap::new();
        let specs: &[(&str, u64)] = &[
            ("arxiv", 3050),            // arXiv ToU: >= 3s single connection
            ("crossref", 95),           // ~10.5 req/s (official polite limit: 50 req/s)
            ("doi_org", 140),           // ~7 req/s official DOI content negotiation
            ("datacite", 160),          // ~6 req/s
            ("dblp", 260),              // ~3.8 req/s polite spacing
            ("openalex", 105),          // ~9.5 req/s (official limit: 10 req/s)
            ("europe_pmc", 140),        // ~7 req/s polite spacing
            ("open_library", 190),      // ~5 req/s polite spacing
            ("semantic_scholar", 1020), // 1 req/s conservative default
            ("ieee", 450),              // ~2.2 req/s
        ];
        for &(name, ms) in specs {
            gates.insert(
                name.to_string(),
                (Duration::from_millis(ms), Arc::new(Mutex::new(None))),
            );
        }
        Self { gates }
    }

    pub async fn acquire(&self, provider: &str) {
        let Some((min_gap, lock)) = self.gates.get(provider) else {
            return;
        };
        let mut last_guard = lock.lock().await;
        if let Some(prev) = *last_guard {
            let elapsed = prev.elapsed();
            if elapsed < *min_gap {
                tokio::time::sleep(*min_gap - elapsed).await;
            }
        }
        *last_guard = Some(Instant::now());
    }
}

/// Offline / deterministic fixture mock registry for A01–A26 regression tests (never used in production runs).
#[derive(Clone, Default)]
pub struct MockProviderTransport {
    responses: Arc<std::sync::Mutex<BTreeMap<(String, String, String), ProviderCallOutcome>>>,
    call_log: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
}

impl MockProviderTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        provider: &str,
        operation: &str,
        key: &str,
        outcome: ProviderCallOutcome,
    ) {
        let mut guard = self.responses.lock().unwrap();
        guard.insert(
            (
                provider.to_string(),
                operation.to_string(),
                key.to_ascii_lowercase(),
            ),
            outcome,
        );
    }

    pub fn call(&self, provider: &str, operation: &str, key: &str) -> ProviderCallOutcome {
        self.call_log.lock().unwrap().push((
            provider.to_string(),
            operation.to_string(),
            key.to_string(),
        ));
        let guard = self.responses.lock().unwrap();
        let norm_key = key.to_ascii_lowercase();
        if let Some(exact) = guard.get(&(provider.to_string(), operation.to_string(), norm_key.clone())) {
            return exact.clone();
        }
        // Fallback wildcard match for search_title substring keys in fixtures
        for ((p, op, k), val) in guard.iter() {
            if p == provider && op == operation && (norm_key.contains(k) || k.contains(&norm_key)) {
                return val.clone();
            }
        }
        ProviderCallOutcome {
            provider: provider.to_string(),
            operation: operation.to_string(),
            sanitized_query: sanitize_url_or_query(key),
            status: ProviderAttemptStatus::NoMatch,
            http_status: Some(200),
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 1,
            error_detail: None,
        }
    }

    pub fn has_registered(&self, provider: &str, operation: &str, key: &str) -> bool {
        let guard = self.responses.lock().unwrap();
        let norm_key = key.to_ascii_lowercase();
        if guard.contains_key(&(provider.to_string(), operation.to_string(), norm_key.clone())) {
            return true;
        }
        guard
            .keys()
            .any(|(p, op, k)| p == provider && op == operation && (norm_key.contains(k) || k.contains(&norm_key)))
    }

    pub fn recorded_calls(&self) -> Vec<(String, String, String)> {
        self.call_log.lock().unwrap().clone()
    }

    pub fn call_count_for_provider(&self, provider: &str) -> usize {
        self.call_log
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _, _)| p == provider)
            .count()
    }
}

#[derive(Debug, Clone)]
pub struct ProviderTestResult {
    pub provider: String,
    pub state: CredentialState,
    pub message_zh: String,
    pub message_en: String,
    pub tested_at: String,
}

/// Extracts `(base_arxiv_id, optional_version)` from an arXiv DataCite DOI (`10.48550/arxiv.<id>`).
pub fn extract_arxiv_from_doi(doi: &str) -> Option<(String, Option<String>)> {
    let lower = doi.trim().to_ascii_lowercase();
    let tail = lower.strip_prefix("10.48550/arxiv.")?.trim().trim_end_matches('/');
    if tail.is_empty() {
        return None;
    }
    if let Some(v_pos) = tail.rfind('v') {
        let suffix = &tail[v_pos + 1..];
        if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) && v_pos > 0 {
            return Some((
                tail[..v_pos].to_string(),
                Some(tail[v_pos..].to_string()),
            ));
        }
    }
    Some((tail.to_string(), None))
}

/// Unified preprint DOI detector covering all major preprint server prefixes across disciplines.
/// Distinguishes bioRxiv/medRxiv numeric preprints (`10.1101/2024...`, `10.1101/123456`) from
/// Cold Spring Harbor formal journals (`10.1101/gad.*`, `10.1101/gr.*`, `10.1101/cshperspect.*`).
pub fn is_preprint_doi(doi: &str) -> bool {
    let d = doi.trim().to_ascii_lowercase();
    if d.starts_with("10.48550/arxiv.")
        || d.starts_with("10.5281/zenodo.")
        || d.starts_with("10.6084/")
        || d.starts_with("10.17605/osf.io/")
        || d.starts_with("10.5061/dryad.")
        || d.starts_with("10.7910/dvn/")
        || d.starts_with("10.17632/")
        || d.starts_with("10.3929/ethz-")
        || d.starts_with("10.21203/rs.")
        || d.starts_with("10.26434/chemrxiv")
        || d.starts_with("10.20944/preprints")
        || d.starts_with("10.2139/ssrn.")
        || d.starts_with("10.31219/osf.io/")
        || d.starts_with("10.31223/x5")
        || d.starts_with("10.31224/osf.io/")
        || d.starts_with("10.31234/osf.io/")
        || d.starts_with("10.31235/osf.io/")
        || d.starts_with("10.22541/au.")
        || d.starts_with("10.1590/scielopreprints.")
    {
        return true;
    }
    if let Some(after) = d.strip_prefix("10.1101/") {
        return after
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false);
    }
    false
}

/// Unified preprint & open-archive repository detector (`arXiv`, `bioRxiv`, `SSRN`, `Zenodo`, `Figshare`, `OSF`, `HAL`, institutional OA portals).
/// Ensures open data/code archives and self-archived institutional mirrors NEVER masquerade as formal peer-reviewed upgrades!
pub fn is_preprint_venue_name(venue: &str) -> bool {
    let v = venue.trim().to_ascii_lowercase();
    if v.is_empty() {
        return false;
    }
    matches!(
        v.as_str(),
        "arxiv"
            | "arxiv.org"
            | "arxiv e-prints"
            | "corr"
            | "biorxiv"
            | "medrxiv"
            | "chemrxiv"
            | "ssrn"
            | "ssrn electronic journal"
            | "research square"
            | "preprints"
            | "preprints.org"
            | "psyarxiv"
            | "socarxiv"
            | "engrxiv"
            | "eartharxiv"
            | "osf preprints"
            | "osf"
            | "authorea"
            | "scielo preprints"
            | "zenodo"
            | "figshare"
            | "dryad"
            | "dataverse"
            | "harvard dataverse"
            | "mendeley data"
            | "hal"
    ) || v.starts_with("arxiv preprint")
        || v.starts_with("arxiv:")
        || v.contains("arxiv.org")
        || v.contains("biorxiv")
        || v.contains("medrxiv")
        || v.contains("chemrxiv")
        || v.starts_with("zenodo (")
        || v.starts_with("zenodo ")
        || v.starts_with("figshare")
        || v.starts_with("hal (")
        || v.starts_with("hal-")
        || v.starts_with("repec:")
        || v.contains("research papers in economics")
        || v.starts_with("publication server")
        || v.starts_with("eprints ")
        || v.contains("research portal")
        || v.starts_with("elib (")
        || v == "max planck digital library"
        || v.starts_with("mpg edoc")
}

/// Infers fine-grained academic venue track (`Main`, `Findings`, `Workshop`, `Extended Abstracts`, `Demo`, `Journal`)
/// from venue/booktitle strings and identifiers (Sec 2.2, A02, A03, A16).
pub fn infer_venue_track(venue: &str, doi: Option<&str>, acl_id: Option<&str>) -> Option<String> {
    let v = venue.to_ascii_lowercase();
    if let Some(aid) = acl_id {
        let al = aid.to_ascii_lowercase();
        if al.contains(".findings-") || v.contains("findings of") {
            return Some("Findings".to_string());
        }
        if al.contains("-demo") || al.contains("demos") || v.contains("system demonstrations") {
            return Some("Demo".to_string());
        }
        if al.contains("nlp4convai")
            || al.contains("workshop")
            || al.starts_with('w')
            || v.contains("workshop")
        {
            return Some("Workshop".to_string());
        }
        if al.contains(".tacl") || al.starts_with('q') || al.starts_with('j') {
            return Some("Journal".to_string());
        }
        return Some("Main".to_string());
    }

    if v.contains("extended abstracts") || v.contains("chi ea") || v.contains("adjunct") || v.contains("companion") {
        return Some("Extended Abstracts".to_string());
    }
    if v.contains("findings of") || v.starts_with("findings ") {
        return Some("Findings".to_string());
    }
    if v.contains("workshop") || v.contains("cvprw") || v.contains("iccvw") || v.contains("eccvw") {
        return Some("Workshop".to_string());
    }
    if v.contains("demonstrations") || v.contains("demo track") {
        return Some("Demo".to_string());
    }
    if let Some(d) = doi {
        let dl = d.to_ascii_lowercase();
        if dl.contains("cvprw") || dl.contains("iccvw") {
            return Some("Workshop".to_string());
        }
    }
    if v.contains("proceedings of the acm on")
        || v.contains("pacmhci")
        || v.contains("pacmmod")
        || v.contains("pacmpl")
        || v.contains("pvldb")
        || v.contains("proceedings of the vldb endowment")
        || v.contains("transactions on")
        || v.contains("journal of")
    {
        return Some("Journal".to_string());
    }
    if v.contains("proceedings of")
        || v.contains("conference on")
        || v.contains("chi ")
        || v.contains("cvpr")
        || v.contains("iccv")
        || v.contains("neurips")
        || v.contains("icml")
        || v.contains("iclr")
        || v.contains("aaai")
    {
        return Some("Main".to_string());
    }
    None
}
