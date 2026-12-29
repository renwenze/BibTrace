use crate::credentials::sanitize_url_or_query;
use crate::models::{
    AuthorName, CandidateVersion, CredentialState, EvidenceRecord, LinkState,
    ProviderAttemptStatus, SourceRole,
};
use crate::normalize::{
    author_sequence_f1, canonical_title_for_match, collapse_ws,
    is_pod_or_facsimile_reprint_publisher, normalize_doi_str, normalize_pages,
    parse_bibtex_authors, sanitize_canonical_venue_name, sanitize_scholarly_search_query,
    strip_book_series_descriptors, strip_latex, strip_publisher_inline_tags, surnames_equivalent,
    title_similarity,
};
use crate::providers::{
    extract_arxiv_from_doi, infer_venue_track, is_preprint_doi, is_preprint_venue_name,
    sanitize_report_record_url, validate_outbound_url, ProviderCallOutcome, ProviderRateLimiters,
    ProviderTestResult, ADAPTER_VERSION,
};
use crate::storage::Storage;
use anyhow::Result;
use chrono::Utc;
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct OnlineProviders {
    client: Client,
    limiters: Arc<ProviderRateLimiters>,
    storage: Storage,
}

impl OnlineProviders {
    pub fn new(storage: Storage) -> Result<Self> {
        // Strict redirect policy verifying every hop against SSRF & private IP ranges (Sec 9.3, A14)
        let redirect_policy = Policy::custom(|attempt| {
            if attempt.previous().len() >= 4 {
                return attempt.error("Too many redirects");
            }
            let url_str = attempt.url().as_str();
            if let Err(e) = validate_outbound_url(url_str) {
                return attempt.error(e.to_string());
            }
            attempt.follow()
        });

        let client = Client::builder()
            .user_agent("BibTrace/2.0 (Academic Citation Verifier; https://github.com/bibtrace/bibtrace)")
            .timeout(Duration::from_secs(15))
            .redirect(redirect_policy)
            .build()?;

        Ok(Self {
            client,
            limiters: Arc::new(ProviderRateLimiters::new()),
            storage,
        })
    }

    pub async fn fetch_acl_anthology_gz_bytes(&self) -> Result<Vec<u8>> {
        let url = "https://aclanthology.org/anthology.bib.gz";
        validate_outbound_url(url)?;
        let resp = self
            .client
            .get(url)
            .timeout(Duration::from_secs(120))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow::anyhow!("HTTP {} from aclanthology.org", resp.status()));
        }
        Ok(resp.bytes().await?.to_vec())
    }

    /// Tests provider connectivity & optional API key using a fixed public sample (`BERT` / `10.18653/v1/N19-1423`).
    /// Never mistakes anonymous access for valid API key verification (Sec 2.4, A20).
    pub async fn test_provider_connection(
        &self,
        provider: &str,
        candidate_key: Option<&str>,
    ) -> ProviderTestResult {
        let now = Utc::now().to_rfc3339();
        let active_key: Option<String> = match candidate_key {
            Some(k) if !k.trim().is_empty() => Some(k.trim().to_string()),
            _ => self.storage.get_decrypted_secret(provider).ok().flatten(),
        };

        let (url, headers, expects_key_proof) = match provider {
            "openalex" => {
                let mut h = Vec::new();
                let has_key = if let Some(k) = &active_key {
                    h.push(("Authorization", format!("Bearer {}", k)));
                    true
                } else {
                    false
                };
                (
                    "https://api.openalex.org/works/https://doi.org/10.18653/v1/N19-1423".to_string(),
                    h,
                    has_key,
                )
            }
            "semantic_scholar" => {
                let mut h = Vec::new();
                let has_key = if let Some(k) = &active_key {
                    h.push(("x-api-key", k.clone()));
                    true
                } else {
                    false
                };
                (
                    "https://api.semanticscholar.org/graph/v1/paper/ACL:N19-1423?fields=title,year".to_string(),
                    h,
                    has_key,
                )
            }
            "ieee" => {
                let Some(k) = &active_key else {
                    return ProviderTestResult {
                        provider: provider.to_string(),
                        state: CredentialState::Unconfigured,
                        message_zh: "IEEE Xplore 需要先粘贴有效的 Metadata API Key 再测试连接。".to_string(),
                        message_en: "IEEE Xplore requires pasting a Metadata API Key before testing.".to_string(),
                        tested_at: now,
                    };
                };
                (
                    format!(
                        "https://ieeexploreapi.ieee.org/api/v1/search/articles?apikey={}&doi=10.1109/CVPR46437.2021.01057&max_records=1",
                        urlencoding_encode(k)
                    ),
                    Vec::new(),
                    true,
                )
            }
            "crossref" => (
                "https://api.crossref.org/works/10.18653/v1/N19-1423".to_string(),
                Vec::new(),
                false,
            ),
            "dblp" => (
                "https://dblp.org/search/publ/api?q=BERT%20Devlin&format=json&h=1".to_string(),
                Vec::new(),
                false,
            ),
            "datacite" => (
                "https://api.datacite.org/dois/10.48550/arxiv.1810.04805".to_string(),
                Vec::new(),
                false,
            ),
            "arxiv" => (
                "https://export.arxiv.org/api/query?id_list=1810.04805".to_string(),
                Vec::new(),
                false,
            ),
            "europe_pmc" => (
                "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query=EXT_ID:30837037&format=json&pageSize=1".to_string(),
                Vec::new(),
                false,
            ),
            "open_library" => (
                "https://openlibrary.org/search.json?isbn=9780262033848&limit=1".to_string(),
                Vec::new(),
                false,
            ),
            _ => {
                return ProviderTestResult {
                    provider: provider.to_string(),
                    state: CredentialState::Valid,
                    message_zh: "本地服务无需联网认证。".to_string(),
                    message_en: "Local provider does not require network authentication.".to_string(),
                    tested_at: now,
                };
            }
        };

        if let Err(e) = validate_outbound_url(&url) {
            return ProviderTestResult {
                provider: provider.to_string(),
                state: CredentialState::ServiceError,
                message_zh: format!("安全策略拦截：{}", e),
                message_en: format!("Blocked by security policy: {}", e),
                tested_at: now,
            };
        }

        self.limiters.acquire(provider).await;
        let mut req = self.client.get(&url);
        for (hk, hv) in headers {
            req = req.header(hk, hv);
        }

        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let is_timeout = e.is_timeout();
                let state = if is_timeout {
                    CredentialState::Timeout
                } else {
                    CredentialState::ServiceError
                };
                let _ = self
                    .storage
                    .record_provider_test(provider, state, &sanitize_url_or_query(&e.to_string()));
                return ProviderTestResult {
                    provider: provider.to_string(),
                    state,
                    message_zh: if is_timeout {
                        "网络请求超时，未清除已有凭据，请检查网络后重试。".to_string()
                    } else {
                        "网络连接异常，未清除已有凭据。".to_string()
                    },
                    message_en: if is_timeout {
                        "Network timeout; existing credentials preserved.".to_string()
                    } else {
                        "Network error; existing credentials preserved.".to_string()
                    },
                    tested_at: now,
                };
            }
        };

        let status = res.status();
        let (state, msg_zh, msg_en) = match status {
            StatusCode::OK => {
                if expects_key_proof {
                    (
                        CredentialState::Valid,
                        "服务连接正常，API Key 验证通过。".to_string(),
                        "Service reachable and API Key verified.".to_string(),
                    )
                } else {
                    (
                        CredentialState::AnonymousAvailable,
                        "公开/匿名接口连接正常（无需 API Key）。".to_string(),
                        "Public/anonymous endpoint reachable (no API Key required).".to_string(),
                    )
                }
            }
            StatusCode::UNAUTHORIZED => (
                CredentialState::AuthFailed,
                "认证失败 (HTTP 401)：API Key 无效或已过期，请核对后重新粘贴。".to_string(),
                "Authentication failed (HTTP 401): Invalid or expired API Key; please re-paste.".to_string(),
            ),
            StatusCode::FORBIDDEN => (
                CredentialState::PermissionDenied,
                "权限不足 (HTTP 403)：账号尚未获批该接口权限，请前往开发者门户核查授权状态。".to_string(),
                "Permission denied (HTTP 403): API access not yet authorized on your account.".to_string(),
            ),
            StatusCode::TOO_MANY_REQUESTS => {
                let retry_after = res
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("60");
                (
                    CredentialState::RateLimited,
                    format!("触发限流 (HTTP 429)：建议等待 {} 秒后重试。", retry_after),
                    format!("Rate limited (HTTP 429): Please retry after {} seconds.", retry_after),
                )
            }
            _ => (
                CredentialState::ServiceError,
                format!("远端服务响应异常 (HTTP {})。", status.as_u16()),
                format!("Remote service error (HTTP {}).", status.as_u16()),
            ),
        };

        let _ = self.storage.record_provider_test(provider, state, &msg_zh);
        ProviderTestResult {
            provider: provider.to_string(),
            state,
            message_zh: msg_zh,
            message_en: msg_en,
            tested_at: now,
        }
    }

    /// Executes an HTTP GET with exponential backoff + jitter on 429 / 5xx (up to 2 retries),
    /// immediate downgrade on 401/403 (never looping anonymous fallbacks, Sec 2.3 & 9.3).
    async fn send_with_retry(
        &self,
        provider: &str,
        url: &str,
        headers: &[(&str, String)],
    ) -> std::result::Result<(u16, String), (ProviderAttemptStatus, Option<u16>, String)> {
        if let Err(e) = validate_outbound_url(url) {
            return Err((ProviderAttemptStatus::Unsupported, None, e.to_string()));
        }

        let max_attempts = 3usize; // initial + up to 2 retries
        for attempt in 1..=max_attempts {
            self.limiters.acquire(provider).await;
            let mut req = self.client.get(url);
            for (k, v) in headers {
                req = req.header(*k, v.clone());
            }

            match req.send().await {
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    if resp.status().is_success() {
                        match resp.text().await {
                            Ok(body) => return Ok((code, body)),
                            Err(e) => {
                                return Err((
                                    ProviderAttemptStatus::InvalidResponse,
                                    Some(code),
                                    sanitize_url_or_query(&e.to_string()),
                                ))
                            }
                        }
                    }
                    if resp.status() == StatusCode::NOT_FOUND {
                        return Err((ProviderAttemptStatus::NoMatch, Some(404), "HTTP 404".to_string()));
                    }
                    if resp.status() == StatusCode::UNAUTHORIZED
                        || resp.status() == StatusCode::FORBIDDEN
                    {
                        return Err((
                            ProviderAttemptStatus::AccessDenied,
                            Some(code),
                            format!("HTTP {} authentication/permission denied", code),
                        ));
                    }
                    if resp.status() == StatusCode::TOO_MANY_REQUESTS || resp.status().is_server_error() {
                        if attempt < max_attempts {
                            let wait_ms = compute_backoff_ms(&resp, attempt);
                            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                            continue;
                        }
                        let st = if resp.status() == StatusCode::TOO_MANY_REQUESTS {
                            ProviderAttemptStatus::RateLimited
                        } else {
                            ProviderAttemptStatus::InvalidResponse
                        };
                        return Err((st, Some(code), format!("HTTP {} after retries", code)));
                    }
                    return Err((
                        ProviderAttemptStatus::InvalidResponse,
                        Some(code),
                        format!("Unexpected HTTP {}", code),
                    ));
                }
                Err(e) => {
                    if attempt < max_attempts && (e.is_timeout() || e.is_connect()) {
                        let wait_ms = (400 * (1u64 << attempt)) + 137;
                        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                        continue;
                    }
                    let st = if e.is_timeout() {
                        ProviderAttemptStatus::Timeout
                    } else {
                        ProviderAttemptStatus::InvalidResponse
                    };
                    return Err((st, None, sanitize_url_or_query(&e.to_string())));
                }
            }
        }
        Err((
            ProviderAttemptStatus::Timeout,
            None,
            "Exhausted retry budget".to_string(),
        ))
    }

    pub async fn crossref_lookup_doi(
        &self,
        entry_id: &str,
        doi: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let clean_doi = normalize_doi_str(doi).unwrap_or_else(|| doi.trim().to_lowercase());
        let cache_key = format!("crossref:{}:doi:{}", ADAPTER_VERSION, clean_doi);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "crossref") {
                if let Ok((cands, evs)) = parse_crossref_single_json(entry_id, &cached_json, "ID_PATH", true) {
                    let status = if cands.is_empty() {
                        ProviderAttemptStatus::NoMatch
                    } else {
                        ProviderAttemptStatus::Ok
                    };
                    return ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_doi,
                        status,
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let mut url = format!("https://api.crossref.org/works/{}", urlencoding_encode(&clean_doi));
        if let Ok(Some(mailto)) = self.storage.get_crossref_mailto() {
            url.push_str(&format!("?mailto={}", urlencoding_encode(&mailto)));
        }

        match self.send_with_retry("crossref", &url, &[]).await {
            Ok((code, body)) => match parse_crossref_single_json(entry_id, &body, "ID_PATH", false) {
                Ok((cands, evs)) => {
                    let ttl = if cands.is_empty() { 6 } else { 168 };
                    let cat = if cands.is_empty() { "NO_MATCH" } else { "SUCCESS" };
                    let _ = self.storage.put_cached_payload(&cache_key, "crossref", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_doi,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "crossref".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: clean_doi,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => {
                if st == ProviderAttemptStatus::NoMatch {
                    let _ = self.storage.put_cached_payload(&cache_key, "crossref", ADAPTER_VERSION, "NO_MATCH", "{}", 6);
                }
                ProviderCallOutcome {
                    provider: "crossref".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: clean_doi,
                    status: st,
                    http_status: code,
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(msg),
                }
            }
        }
    }

    /// Official DOI Foundation Content Negotiation (`https://doi.org/<doi>` with `Accept: application/vnd.citationstyles.csl+json`),
    /// resolving DOIs across ALL global registration agencies (Crossref, DataCite, JaLC, mEDRA, ISTIC, KISTI, OP).
    pub async fn doi_org_lookup_csl(
        &self,
        entry_id: &str,
        doi: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let clean_doi = normalize_doi_str(doi).unwrap_or_else(|| doi.trim().to_lowercase());
        let cache_key = format!("doi_org:{}:csl:{}", ADAPTER_VERSION, clean_doi);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "doi_org") {
                if let Ok((cands, evs)) = parse_csl_single_json(entry_id, &clean_doi, &cached_json, "ID_PATH", true) {
                    return ProviderCallOutcome {
                        provider: "doi_org".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_doi,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let url = format!("https://doi.org/{}", urlencoding_encode(&clean_doi));
        let headers = [(
            "Accept",
            "application/vnd.citationstyles.csl+json".to_string(),
        )];

        match self.send_with_retry("doi_org", &url, &headers).await {
            Ok((code, body)) => match parse_csl_single_json(entry_id, &clean_doi, &body, "ID_PATH", false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "doi_org", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "doi_org".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_doi,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "doi_org".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: clean_doi,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "doi_org".to_string(),
                operation: "lookup_id".to_string(),
                sanitized_query: clean_doi,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn crossref_search_title(
        &self,
        entry_id: &str,
        query: &str,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let norm_q = canonical_title_for_match(query);
        let cache_key = format!("crossref:{}:title:{}:{}", ADAPTER_VERSION, match_track, norm_q);
        let ttl_cat = if match_track == "VERSION_CHASE" {
            ("VERSION_SEARCH", 24)
        } else {
            ("SUCCESS", 168)
        };

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "crossref") {
                if let Ok((cands, evs)) = parse_crossref_list_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let clean_q = sanitize_scholarly_search_query(query);
        let effective_q = if clean_q.len() >= 4 { clean_q.as_str() } else { query };
        let mut url = format!(
            "https://api.crossref.org/works?query.bibliographic={}&rows=10",
            urlencoding_encode(effective_q)
        );
        if let Ok(Some(mailto)) = self.storage.get_crossref_mailto() {
            url.push_str(&format!("&mailto={}", urlencoding_encode(&mailto)));
        }

        match self.send_with_retry("crossref", &url, &[]).await {
            Ok((code, body)) => match parse_crossref_list_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ttl_cat };
                    let _ = self.storage.put_cached_payload(&cache_key, "crossref", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "crossref".to_string(),
                    operation: "search_title".to_string(),
                    sanitized_query: query.to_string(),
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "crossref".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: query.to_string(),
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    /// Dedicated Crossref book/monograph search filtering out journal book-reviews!
    pub async fn crossref_search_book(
        &self,
        entry_id: &str,
        title_query: &str,
        author_hint: Option<&str>,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let combined_q = match author_hint {
            Some(a) if !a.trim().is_empty() => format!("{} {}", title_query, a.trim()),
            _ => title_query.to_string(),
        };
        let norm_q = canonical_title_for_match(&combined_q);
        let cache_key = format!("crossref:{}:book:{}:{}", ADAPTER_VERSION, match_track, norm_q);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "crossref") {
                if let Ok((cands, evs)) = parse_crossref_list_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_book".to_string(),
                        sanitized_query: combined_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let mut url = format!(
            "https://api.crossref.org/works?query.bibliographic={}&filter=type:book,type:monograph,type:edited-book,type:reference-book&rows=5",
            urlencoding_encode(&combined_q)
        );
        if let Ok(Some(mailto)) = self.storage.get_crossref_mailto() {
            url.push_str(&format!("&mailto={}", urlencoding_encode(&mailto)));
        }

        match self.send_with_retry("crossref", &url, &[]).await {
            Ok((code, body)) => match parse_crossref_list_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "crossref", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_book".to_string(),
                        sanitized_query: combined_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "crossref".to_string(),
                    operation: "search_book".to_string(),
                    sanitized_query: combined_q,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "crossref".to_string(),
                operation: "search_book".to_string(),
                sanitized_query: combined_q,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    /// Dedicated Crossref book-chapter (`@incollection` / `@inbook`) search combining chapter title + parent `booktitle` + author.
    pub async fn crossref_search_book_chapter(
        &self,
        entry_id: &str,
        chapter_title: &str,
        booktitle_opt: Option<&str>,
        author_hint: Option<&str>,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let mut parts = vec![chapter_title.trim()];
        if let Some(bt) = booktitle_opt.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            parts.push(bt);
        }
        if let Some(au) = author_hint.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            parts.push(au);
        }
        let combined_q = parts.join(" ");
        let norm_q = canonical_title_for_match(&combined_q);
        let cache_key = format!("crossref:{}:chapter:{}:{}", ADAPTER_VERSION, match_track, norm_q);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "crossref") {
                if let Ok((cands, evs)) = parse_crossref_list_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_book_chapter".to_string(),
                        sanitized_query: combined_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let mut url = format!(
            "https://api.crossref.org/works?query.bibliographic={}&filter=type:book-chapter,type:book-section,type:book,type:monograph,type:edited-book&rows=6",
            urlencoding_encode(&combined_q)
        );
        if let Ok(Some(mailto)) = self.storage.get_crossref_mailto() {
            url.push_str(&format!("&mailto={}", urlencoding_encode(&mailto)));
        }

        match self.send_with_retry("crossref", &url, &[]).await {
            Ok((code, body)) => match parse_crossref_list_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "crossref", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_book_chapter".to_string(),
                        sanitized_query: combined_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "crossref".to_string(),
                    operation: "search_book_chapter".to_string(),
                    sanitized_query: combined_q,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "crossref".to_string(),
                operation: "search_book_chapter".to_string(),
                sanitized_query: combined_q,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    /// Universal bibliographic coordinate reverse lookup (`Author + Year + Volume/FirstPage`)
    /// for journal articles whose original foreign-language title differs from the cited English translated title.
    pub async fn crossref_search_by_biblio_coords(
        &self,
        entry_id: &str,
        author_family: &str,
        year: i32,
        volume_opt: Option<&str>,
        pages_opt: Option<&str>,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let disp_q = format!(
            "author:{} year:{} vol:{} pp:{}",
            author_family.trim(),
            year,
            volume_opt.unwrap_or("-"),
            pages_opt.unwrap_or("-")
        );
        let cache_key = format!(
            "crossref:{}:coords:{}:{}",
            ADAPTER_VERSION,
            author_family.trim().to_ascii_lowercase(),
            year
        );

        let target_first_page = pages_opt
            .map(normalize_pages)
            .and_then(|p| p.split('-').next().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty());
        let target_vol = volume_opt.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());

        let filter_coords = |cands: Vec<CandidateVersion>, evs: Vec<EvidenceRecord>| -> (Vec<CandidateVersion>, Vec<EvidenceRecord>) {
            let mut out_c = Vec::new();
            let mut keep_ev_ids = Vec::new();
            for c in cands {
                let author_ok = c.authors.iter().any(|a| surnames_equivalent(&a.family, author_family));
                if !author_ok {
                    continue;
                }
                let page_ok = match (&target_first_page, &c.pages) {
                    (Some(tp), Some(cp)) => cp
                        .split('-')
                        .next()
                        .map(|s| s.trim().eq_ignore_ascii_case(tp))
                        .unwrap_or(false),
                    _ => false,
                };
                let vol_ok = match (&target_vol, &c.volume) {
                    (Some(tv), Some(cv)) => cv.trim().eq_ignore_ascii_case(tv) || cv.ends_with(tv),
                    _ => false,
                };
                if page_ok || (vol_ok && target_first_page.is_none()) {
                    keep_ev_ids.extend(c.evidence_ids.iter().cloned());
                    out_c.push(c);
                }
            }
            let out_e = evs
                .into_iter()
                .filter(|e| keep_ev_ids.contains(&e.evidence_id))
                .collect();
            (out_c, out_e)
        };

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "crossref") {
                if let Ok((cands, evs)) = parse_crossref_list_json(entry_id, &cached_json, match_track, true) {
                    let (fc, fe) = filter_coords(cands, evs);
                    return ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_coords".to_string(),
                        sanitized_query: disp_q,
                        status: if fc.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: fc,
                        evidence: fe,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let mut url = format!(
            "https://api.crossref.org/works?query.author={}&filter=from-pub-date:{}-01-01,until-pub-date:{}-12-31,type:journal-article&rows=18",
            urlencoding_encode(author_family.trim()),
            year,
            year
        );
        if let Ok(Some(mailto)) = self.storage.get_crossref_mailto() {
            url.push_str(&format!("&mailto={}", urlencoding_encode(&mailto)));
        }

        match self.send_with_retry("crossref", &url, &[]).await {
            Ok((code, body)) => match parse_crossref_list_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let _ = self.storage.put_cached_payload(&cache_key, "crossref", ADAPTER_VERSION, "SUCCESS", &body, 168);
                    let (fc, fe) = filter_coords(cands, evs);
                    ProviderCallOutcome {
                        provider: "crossref".to_string(),
                        operation: "search_coords".to_string(),
                        sanitized_query: disp_q,
                        status: if fc.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: fc,
                        evidence: fe,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "crossref".to_string(),
                    operation: "search_coords".to_string(),
                    sanitized_query: disp_q,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "crossref".to_string(),
                operation: "search_coords".to_string(),
                sanitized_query: disp_q,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn open_library_lookup_isbn(
        &self,
        entry_id: &str,
        isbn: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let clean_isbn: String = isbn.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let cache_key = format!("open_library:{}:isbn:{}", ADAPTER_VERSION, clean_isbn);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "open_library") {
                if let Ok((cands, evs)) = parse_open_library_search_json(entry_id, &cached_json, "ID_PATH", true) {
                    return ProviderCallOutcome {
                        provider: "open_library".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_isbn,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let url = format!(
            "https://openlibrary.org/search.json?isbn={}&limit=8&fields=key,title,subtitle,author_name,first_publish_year,publish_year,publisher,isbn,edition_count",
            urlencoding_encode(&clean_isbn)
        );
        match self.send_with_retry("open_library", &url, &[]).await {
            Ok((code, body)) => match parse_open_library_search_json(entry_id, &body, "ID_PATH", false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "open_library", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "open_library".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_isbn,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "open_library".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: clean_isbn,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "open_library".to_string(),
                operation: "lookup_id".to_string(),
                sanitized_query: clean_isbn,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn open_library_search_book(
        &self,
        entry_id: &str,
        title_query: &str,
        author_hint: Option<&str>,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let main_title = title_query.split(':').next().unwrap_or(title_query).trim();
        let q_title = if main_title.len() >= 5 { main_title } else { title_query };
        let disp_q = match author_hint {
            Some(a) if !a.trim().is_empty() => format!("{} ({})", title_query, a.trim()),
            _ => title_query.to_string(),
        };
        let cache_key = format!(
            "open_library:{}:title:{}:{}",
            ADAPTER_VERSION,
            match_track,
            canonical_title_for_match(&disp_q)
        );

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "open_library") {
                if let Ok((cands, evs)) = parse_open_library_search_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "open_library".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: disp_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let mut url = format!(
            "https://openlibrary.org/search.json?title={}&limit=15&fields=key,title,subtitle,author_name,first_publish_year,publish_year,publisher,isbn,edition_count",
            urlencoding_encode(q_title)
        );
        if let Some(a) = author_hint {
            let clean_a = a.trim();
            if !clean_a.is_empty() {
                url.push_str(&format!("&author={}", urlencoding_encode(clean_a)));
            }
        }

        match self.send_with_retry("open_library", &url, &[]).await {
            Ok((code, body)) => match parse_open_library_search_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "open_library", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "open_library".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: disp_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "open_library".to_string(),
                    operation: "search_title".to_string(),
                    sanitized_query: disp_q,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "open_library".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: disp_q,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn europe_pmc_search(
        &self,
        entry_id: &str,
        query: &str,
        is_doi_lookup: bool,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let op = if is_doi_lookup { "lookup_id" } else { "search_title" };
        let cache_key = format!(
            "europe_pmc:{}:{}:{}:{}",
            ADAPTER_VERSION,
            op,
            match_track,
            canonical_title_for_match(query)
        );

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "europe_pmc") {
                if let Ok((cands, evs)) = parse_europe_pmc_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "europe_pmc".to_string(),
                        operation: op.to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let epmc_q = if is_doi_lookup {
            format!("DOI:\"{}\"", query.replace('"', ""))
        } else {
            let clean_q = sanitize_scholarly_search_query(query);
            if clean_q.len() >= 4 {
                format!("TITLE:({})", clean_q)
            } else {
                format!("TITLE:\"{}\"", query.replace('"', " "))
            }
        };
        let url = format!(
            "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query={}&resultType=core&pageSize=8&format=json",
            urlencoding_encode(&epmc_q)
        );

        match self.send_with_retry("europe_pmc", &url, &[]).await {
            Ok((code, body)) => match parse_europe_pmc_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "europe_pmc", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "europe_pmc".to_string(),
                        operation: op.to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "europe_pmc".to_string(),
                    operation: op.to_string(),
                    sanitized_query: query.to_string(),
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "europe_pmc".to_string(),
                operation: op.to_string(),
                sanitized_query: query.to_string(),
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn datacite_lookup_doi(
        &self,
        entry_id: &str,
        doi: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let clean_doi = normalize_doi_str(doi).unwrap_or_else(|| doi.trim().to_lowercase());
        let cache_key = format!("datacite:{}:doi:{}", ADAPTER_VERSION, clean_doi);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "datacite") {
                if let Ok((cands, evs)) = parse_datacite_json(entry_id, &cached_json, true) {
                    return ProviderCallOutcome {
                        provider: "datacite".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_doi,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let url = format!("https://api.datacite.org/dois/{}", urlencoding_encode(&clean_doi));
        match self.send_with_retry("datacite", &url, &[]).await {
            Ok((code, body)) => match parse_datacite_json(entry_id, &body, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() {
                        ("NO_MATCH", 6)
                    } else {
                        ("SUCCESS", 168)
                    };
                    let _ = self.storage.put_cached_payload(&cache_key, "datacite", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "datacite".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: clean_doi,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "datacite".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: clean_doi,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "datacite".to_string(),
                operation: "lookup_id".to_string(),
                sanitized_query: clean_doi,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn dblp_search(
        &self,
        entry_id: &str,
        query: &str,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let norm_q = canonical_title_for_match(query);
        let cache_key = format!("dblp:{}:q:{}:{}", ADAPTER_VERSION, match_track, norm_q);

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "dblp") {
                if let Ok((cands, evs)) = parse_dblp_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "dblp".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let clean_q = sanitize_scholarly_search_query(query);
        let effective_q = if clean_q.len() >= 4 { clean_q.as_str() } else { query };
        let url = format!(
            "https://dblp.org/search/publ/api?q={}&format=json&h=8",
            urlencoding_encode(effective_q)
        );

        match self.send_with_retry("dblp", &url, &[]).await {
            Ok((code, body)) => match parse_dblp_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() {
                        ("NO_MATCH", 6)
                    } else if match_track == "VERSION_CHASE" {
                        ("VERSION_SEARCH", 24)
                    } else {
                        ("SUCCESS", 168)
                    };
                    let _ = self.storage.put_cached_payload(&cache_key, "dblp", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "dblp".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "dblp".to_string(),
                    operation: "search_title".to_string(),
                    sanitized_query: query.to_string(),
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "dblp".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: query.to_string(),
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn arxiv_lookup_id(
        &self,
        entry_id: &str,
        arxiv_base: &str,
        explicit_ver: Option<&str>,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let full_id = match explicit_ver {
            Some(v) if !v.is_empty() => format!("{}{}", arxiv_base, v),
            _ => arxiv_base.to_string(),
        };
        let cache_key = format!("arxiv:{}:id:{}", ADAPTER_VERSION, full_id.to_lowercase());

        if use_cache {
            if let Ok(Some((cached_xml, _))) = self.storage.get_cached_payload(&cache_key, "arxiv") {
                if let Ok((cands, evs)) = parse_arxiv_atom_xml(entry_id, &cached_xml, "ID_PATH", true) {
                    return ProviderCallOutcome {
                        provider: "arxiv".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: full_id,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let url = format!(
            "https://export.arxiv.org/api/query?id_list={}",
            urlencoding_encode(&full_id)
        );

        match self.send_with_retry("arxiv", &url, &[]).await {
            Ok((code, xml_body)) => match parse_arxiv_atom_xml(entry_id, &xml_body, "ID_PATH", false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() {
                        ("NO_MATCH", 6)
                    } else {
                        ("SUCCESS", 168)
                    };
                    let _ = self.storage.put_cached_payload(&cache_key, "arxiv", ADAPTER_VERSION, cat, &xml_body, ttl);
                    ProviderCallOutcome {
                        provider: "arxiv".to_string(),
                        operation: "lookup_id".to_string(),
                        sanitized_query: full_id,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "arxiv".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: full_id,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "arxiv".to_string(),
                operation: "lookup_id".to_string(),
                sanitized_query: full_id,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn arxiv_search_title(
        &self,
        entry_id: &str,
        query_title: &str,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let norm_q = canonical_title_for_match(query_title);
        let cache_key = format!("arxiv:{}:title:{}", ADAPTER_VERSION, norm_q);

        if use_cache {
            if let Ok(Some((cached_xml, _))) = self.storage.get_cached_payload(&cache_key, "arxiv") {
                if let Ok((cands, evs)) = parse_arxiv_atom_xml(entry_id, &cached_xml, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "arxiv".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query_title.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let clean_q = sanitize_scholarly_search_query(query_title);
        let search_q = if clean_q.len() >= 4 {
            format!("ti:\"{}\"", clean_q)
        } else {
            format!("ti:\"{}\"", query_title.replace('"', ""))
        };
        let url = format!(
            "https://export.arxiv.org/api/query?search_query={}&max_results=5",
            urlencoding_encode(&search_q)
        );

        match self.send_with_retry("arxiv", &url, &[]).await {
            Ok((code, xml_body)) => match parse_arxiv_atom_xml(entry_id, &xml_body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "arxiv", ADAPTER_VERSION, cat, &xml_body, ttl);
                    ProviderCallOutcome {
                        provider: "arxiv".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query_title.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "arxiv".to_string(),
                    operation: "search_title".to_string(),
                    sanitized_query: query_title.to_string(),
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "arxiv".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: query_title.to_string(),
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn openalex_search(
        &self,
        entry_id: &str,
        query: &str,
        is_doi: bool,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let cache_key = format!(
            "openalex:{}:{}:{}:{}",
            ADAPTER_VERSION,
            if is_doi { "doi" } else { "title" },
            match_track,
            canonical_title_for_match(query)
        );

        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "openalex") {
                if let Ok((cands, evs)) = parse_openalex_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "openalex".to_string(),
                        operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let url = if is_doi {
            format!(
                "https://api.openalex.org/works?filter=doi:https://doi.org/{}&per-page=3",
                urlencoding_encode(query)
            )
        } else {
            let clean_q = sanitize_scholarly_search_query(query);
            let effective_q = if clean_q.len() >= 4 { clean_q.as_str() } else { query };
            format!(
                "https://api.openalex.org/works?search={}&per-page=8",
                urlencoding_encode(effective_q)
            )
        };

        let mut headers = Vec::new();
        if let Ok(Some(secret)) = self.storage.get_decrypted_secret("openalex") {
            headers.push(("Authorization", format!("Bearer {}", secret)));
        }

        match self.send_with_retry("openalex", &url, &headers).await {
            Ok((code, body)) => match parse_openalex_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "openalex", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "openalex".to_string(),
                        operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "openalex".to_string(),
                    operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                    sanitized_query: query.to_string(),
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "openalex".to_string(),
                operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                sanitized_query: query.to_string(),
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn semantic_scholar_search(
        &self,
        entry_id: &str,
        query: &str,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let cache_key = format!(
            "semantic_scholar:{}:q:{}:{}",
            ADAPTER_VERSION,
            match_track,
            canonical_title_for_match(query)
        );

        if use_cache {
            if let Ok(Some((cached_json, _))) =
                self.storage.get_cached_payload(&cache_key, "semantic_scholar")
            {
                if let Ok((cands, evs)) = parse_s2_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "semantic_scholar".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let url = format!(
            "https://api.semanticscholar.org/graph/v1/paper/search?query={}&limit=5&fields=title,authors,year,venue,publicationVenue,externalIds,url",
            urlencoding_encode(query)
        );
        let mut headers = Vec::new();
        if let Ok(Some(secret)) = self.storage.get_decrypted_secret("semantic_scholar") {
            headers.push(("x-api-key", secret));
        }

        match self.send_with_retry("semantic_scholar", &url, &headers).await {
            Ok((code, body)) => match parse_s2_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(
                        &cache_key,
                        "semantic_scholar",
                        ADAPTER_VERSION,
                        cat,
                        &body,
                        ttl,
                    );
                    ProviderCallOutcome {
                        provider: "semantic_scholar".to_string(),
                        operation: "search_title".to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "semantic_scholar".to_string(),
                    operation: "search_title".to_string(),
                    sanitized_query: query.to_string(),
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "semantic_scholar".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: query.to_string(),
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(msg),
            },
        }
    }

    pub async fn ieee_search(
        &self,
        entry_id: &str,
        query: &str,
        is_doi: bool,
        match_track: &str,
        use_cache: bool,
    ) -> ProviderCallOutcome {
        let started = Instant::now();
        let Ok(Some(api_key)) = self.storage.get_decrypted_secret("ieee") else {
            return ProviderCallOutcome::skipped(
                "ieee",
                if is_doi { "lookup_id" } else { "search_title" },
                query,
                ProviderAttemptStatus::AccessDenied,
                "IEEE API Key not configured or cannot be decrypted",
            );
        };

        let cache_key = format!(
            "ieee:{}:{}:{}",
            ADAPTER_VERSION,
            if is_doi { "doi" } else { "title" },
            canonical_title_for_match(query)
        );
        if use_cache {
            if let Ok(Some((cached_json, _))) = self.storage.get_cached_payload(&cache_key, "ieee") {
                if let Ok((cands, evs)) = parse_ieee_json(entry_id, &cached_json, match_track, true) {
                    return ProviderCallOutcome {
                        provider: "ieee".to_string(),
                        operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                        sanitized_query: query.to_string(),
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(200),
                        candidates: cands,
                        evidence: evs,
                        from_cache: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    };
                }
            }
        }

        let param_name = if is_doi { "doi" } else { "article_title" };
        let wire_url = format!(
            "https://ieeexploreapi.ieee.org/api/v1/search/articles?apikey={}&{}={}&max_records=5",
            urlencoding_encode(&api_key),
            param_name,
            urlencoding_encode(query)
        );
        let safe_q = sanitize_url_or_query(&wire_url);

        match self.send_with_retry("ieee", &wire_url, &[]).await {
            Ok((code, body)) => match parse_ieee_json(entry_id, &body, match_track, false) {
                Ok((cands, evs)) => {
                    let (cat, ttl) = if cands.is_empty() { ("NO_MATCH", 6) } else { ("SUCCESS", 168) };
                    let _ = self.storage.put_cached_payload(&cache_key, "ieee", ADAPTER_VERSION, cat, &body, ttl);
                    ProviderCallOutcome {
                        provider: "ieee".to_string(),
                        operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                        sanitized_query: safe_q,
                        status: if cands.is_empty() {
                            ProviderAttemptStatus::NoMatch
                        } else {
                            ProviderAttemptStatus::Ok
                        },
                        http_status: Some(code),
                        candidates: cands,
                        evidence: evs,
                        from_cache: false,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        error_detail: None,
                    }
                }
                Err(e) => ProviderCallOutcome {
                    provider: "ieee".to_string(),
                    operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                    sanitized_query: safe_q,
                    status: ProviderAttemptStatus::InvalidResponse,
                    http_status: Some(code),
                    candidates: Vec::new(),
                    evidence: Vec::new(),
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: Some(e.to_string()),
                },
            },
            Err((st, code, msg)) => ProviderCallOutcome {
                provider: "ieee".to_string(),
                operation: if is_doi { "lookup_id" } else { "search_title" }.to_string(),
                sanitized_query: safe_q,
                status: st,
                http_status: code,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: Some(sanitize_url_or_query(&msg)),
            },
        }
    }
}

fn compute_backoff_ms(resp: &Response, attempt: usize) -> u64 {
    if let Some(ra) = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
    {
        return (ra.min(12) * 1000) + 125;
    }
    (600 * (1u64 << attempt)) + 173
}

fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn hash_observed(obs: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_string(obs).unwrap_or_default().as_bytes());
    hex::encode(&hasher.finalize()[..8])
}

fn parse_crossref_single_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(msg) = v.get("message") else {
        return Ok((Vec::new(), Vec::new()));
    };
    if msg.is_null() || msg.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        return Ok((Vec::new(), Vec::new()));
    }
    if let Some((cand, ev)) = crossref_item_to_candidate(entry_id, msg, 0, match_track, from_cache) {
        Ok((vec![cand], vec![ev]))
    } else {
        Ok((Vec::new(), Vec::new()))
    }
}

fn is_umbrella_book_series_title(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    l.starts_with("lecture notes in ")
        || l.starts_with("springer proceedings in ")
        || l.starts_with("springer series in ")
        || l.starts_with("springer tracts in ")
        || l.starts_with("communications in computer and information science")
        || l.starts_with("advances in intelligent systems and computing")
        || l.starts_with("ifip advances in information and communication technology")
        || l.starts_with("studies in systems, decision and control")
        || l.starts_with("studies in computational intelligence")
        || l.starts_with("studies in fuzziness")
        || l.starts_with("emergence, complexity and computation")
        || l.starts_with("progress in marine science and technology")
        || l.ends_with(" ebooks")
        || l.ends_with(" ebook")
}

/// Selects the most specific conference/book/journal title from Crossref/CSL `container-title`
/// (which often lists both an umbrella series like `"Springer Proceedings in Physics"` or
/// `"Lecture Notes in Computer Science"` AND the specific volume `"Traffic and Granular Flow 2019"`).
fn pick_specific_container_title(node: Option<&Value>) -> Option<String> {
    let node = node?;
    if let Some(s) = node.as_str() {
        let clean = sanitize_canonical_venue_name(s);
        return if clean.is_empty() { None } else { Some(clean) };
    }
    let arr = node.as_array()?;
    let cleaned: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str())
        .map(sanitize_canonical_venue_name)
        .filter(|s| !s.is_empty())
        .collect();
    cleaned
        .iter()
        .find(|s| !is_umbrella_book_series_title(s))
        .cloned()
        .or_else(|| cleaned.into_iter().next())
}

fn parse_crossref_list_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(items) = v.pointer("/message/items").and_then(|i| i.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut cands = Vec::new();
    let mut evs = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Some((c, e)) = crossref_item_to_candidate(entry_id, item, idx, match_track, from_cache) {
            cands.push(c);
            evs.push(e);
        }
    }
    Ok((cands, evs))
}

fn crossref_item_to_candidate(
    entry_id: &str,
    item: &Value,
    idx: usize,
    match_track: &str,
    from_cache: bool,
) -> Option<(CandidateVersion, EvidenceRecord)> {
    let raw_cr_title = item
        .get("title")
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|s| s.as_str())?;
    let cr_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("unknown");

    // Detect classic journal book-review pattern in Crossref (e.g. `<i>Book Title.</i>Book Author` with `journal-article` and empty `author`)
    let has_empty_authors = item
        .get("author")
        .and_then(|a| a.as_array())
        .map(|a| a.is_empty())
        .unwrap_or(true);
    let is_book_review_pattern = cr_type == "journal-article"
        && has_empty_authors
        && (raw_cr_title.contains("</i>") || raw_cr_title.to_ascii_lowercase().starts_with("book review"));

    let base_title = collapse_ws(&strip_latex(&strip_publisher_inline_tags(raw_cr_title)));
    if base_title.is_empty() {
        return None;
    }

    // Crossref stores subtitles in a separate `subtitle: [...]` array (e.g. Springer / ACM / Wiley).
    // Rejoin `Main Title: Subtitle` so full BibTeX titles match deterministically without needing an LLM!
    let subtitle_opt = item
        .get("subtitle")
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|s| s.as_str())
        .map(|s| collapse_ws(&strip_latex(&strip_publisher_inline_tags(s))))
        .filter(|sub| !sub.is_empty());

    let title = match subtitle_opt {
        Some(sub)
            if !base_title
                .to_lowercase()
                .contains(&sub.to_lowercase()) =>
        {
            format!("{}: {}", base_title.trim_end_matches(':').trim(), sub)
        }
        _ => base_title,
    };

    let doi = item
        .get("DOI")
        .and_then(|d| d.as_str())
        .and_then(normalize_doi_str);

    let mut authors = Vec::new();
    let mut author_display = Vec::new();
    if let Some(arr) = item.get("author").and_then(|a| a.as_array()) {
        for a in arr {
            let fam = a.get("family").and_then(|s| s.as_str()).unwrap_or("").trim();
            let giv = a.get("given").and_then(|s| s.as_str()).unwrap_or("").trim();
            let org = a.get("name").and_then(|s| s.as_str()).unwrap_or("").trim();
            if !fam.is_empty() {
                let raw = if giv.is_empty() {
                    fam.to_string()
                } else {
                    format!("{}, {}", fam, giv)
                };
                author_display.push(raw.clone());
                if let Some(parsed) = parse_bibtex_authors(&raw).into_iter().next() {
                    authors.push(parsed);
                }
            } else if !org.is_empty() {
                author_display.push(org.to_string());
                authors.push(AuthorName {
                    raw: org.to_string(),
                    family: org.to_string(),
                    given: String::new(),
                    normalized_full: org.to_lowercase(),
                    initials: String::new(),
                    is_institution: true,
                    is_others: false,
                });
            }
        }
    }

    let mut editors = Vec::new();
    let mut editor_display = Vec::new();
    if let Some(arr) = item.get("editor").and_then(|a| a.as_array()) {
        for a in arr {
            let fam = a.get("family").and_then(|s| s.as_str()).unwrap_or("").trim();
            let giv = a.get("given").and_then(|s| s.as_str()).unwrap_or("").trim();
            if !fam.is_empty() {
                let raw = if giv.is_empty() {
                    fam.to_string()
                } else {
                    format!("{}, {}", fam, giv)
                };
                editor_display.push(raw.clone());
                if let Some(parsed) = parse_bibtex_authors(&raw).into_iter().next() {
                    editors.push(parsed);
                }
            }
        }
    }
    // For edited books (`edited-book`) where Crossref has `editor` but empty `author`, allow editor matching
    if authors.is_empty()
        && !editors.is_empty()
        && matches!(cr_type, "book" | "edited-book" | "reference-book" | "monograph")
    {
        authors = editors.clone();
        author_display = editor_display.clone();
    }

    let isbn = item
        .get("ISBN")
        .and_then(|i| i.as_array())
        .map(|arr| {
            let mut list = Vec::new();
            for v in arr {
                if let Some(s) = v.as_str() {
                    let clean: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
                    if !clean.is_empty() && !list.contains(&clean) {
                        list.push(clean);
                    }
                }
            }
            list.join(",")
        })
        .filter(|s| !s.is_empty());

    let venue = pick_specific_container_title(item.get("container-title"));

    let (year, alt_years, date_type, date_raw, date_precision) = extract_crossref_date(item);
    let pages = item.get("page").and_then(|s| s.as_str()).map(normalize_pages);
    let article_number = item
        .get("article-number")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string());
    let volume = item
        .get("volume")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string());
    let number = item
        .get("issue")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string());
    let publisher = item
        .get("publisher")
        .and_then(|s| s.as_str())
        .map(|s| collapse_ws(s));

    let record_id = doi.clone().unwrap_or_else(|| format!("cr_{}", idx));
    let record_url = doi
        .as_ref()
        .map(|d| format!("https://doi.org/{}", d))
        .or_else(|| {
            item.get("URL")
                .and_then(|u| u.as_str())
                .and_then(sanitize_report_record_url)
        });

    let cr_arxiv = doi.as_deref().and_then(extract_arxiv_from_doi);
    let is_cr_preprint = cr_type == "posted-content"
        || cr_type == "preprint"
        || doi.as_deref().map(is_preprint_doi).unwrap_or(false)
        || venue.as_deref().map(is_preprint_venue_name).unwrap_or(false);

    let track = if is_cr_preprint {
        None
    } else {
        venue
            .as_deref()
            .and_then(|v| infer_venue_track(v, doi.as_deref(), None))
    };

    let version_type = if is_book_review_pattern {
        "BOOK_REVIEW"
    } else if is_cr_preprint {
        "PREPRINT"
    } else if matches!(
        cr_type,
        "book" | "monograph" | "edited-book" | "reference-book"
    ) {
        "BOOK_FORMAL"
    } else if matches!(cr_type, "book-chapter" | "book-section") {
        "BOOK_CHAPTER_FORMAL"
    } else if cr_type == "journal-article" {
        "JOURNAL_FORMAL"
    } else if cr_type == "proceedings-article" {
        if track.as_deref() == Some("Workshop") {
            "WORKSHOP"
        } else {
            "CONFERENCE_FORMAL"
        }
    } else {
        "CONFERENCE_FORMAL"
    };

    let mut obs = BTreeMap::new();
    obs.insert("title".to_string(), title.clone());
    if !author_display.is_empty() {
        obs.insert("author".to_string(), author_display.join(" and "));
    }
    if let Some(y) = year {
        obs.insert("year".to_string(), y.to_string());
    }
    if let Some(dt) = &date_type {
        obs.insert("date_type".to_string(), dt.clone());
    }
    if let Some(v) = &venue {
        let key = if cr_type == "journal-article" {
            "journal"
        } else {
            "booktitle"
        };
        obs.insert(key.to_string(), v.clone());
    }
    if let Some(tr) = &track {
        obs.insert("track".to_string(), tr.clone());
    }
    if let Some(p) = &pages {
        obs.insert("pages".to_string(), p.clone());
    }
    if let Some(an) = &article_number {
        obs.insert("article_number".to_string(), an.clone());
    }
    if let Some(vol) = &volume {
        obs.insert("volume".to_string(), vol.clone());
    }
    if let Some(num) = &number {
        obs.insert("number".to_string(), num.clone());
    }
    if let Some(pub_s) = &publisher {
        obs.insert("publisher".to_string(), pub_s.clone());
    }
    if let Some(d) = &doi {
        obs.insert("doi".to_string(), d.clone());
    }
    // Extract explicit Crossref preprint-formal relations (`is-preprint-of` / `has-preprint`)
    if let Some(rel_doi) = item
        .pointer("/relation/is-preprint-of/0/id")
        .or_else(|| item.pointer("/relation/has-preprint/0/id"))
        .and_then(|s| s.as_str())
    {
        obs.insert("related_doi".to_string(), rel_doi.to_lowercase());
    }

    if !editor_display.is_empty() {
        obs.insert("editor".to_string(), editor_display.join(" and "));
    }
    if !alt_years.is_empty() {
        obs.insert(
            "alt_years".to_string(),
            alt_years.iter().map(|y| y.to_string()).collect::<Vec<_>>().join(","),
        );
    }
    if let Some(ib) = &isbn {
        obs.insert("isbn".to_string(), ib.clone());
    }
    let ev_id = format!("ev:{}:cr:{}", entry_id, record_id);
    let ev = EvidenceRecord {
        evidence_id: ev_id.clone(),
        provider: "crossref".to_string(),
        source_role: SourceRole::Registry,
        record_id: record_id.clone(),
        record_url: record_url.clone(),
        url_label: "DOI".to_string(),
        retrieved_at: Utc::now().to_rfc3339(),
        link_state: LinkState::IdDerived,
        snapshot_hash: hash_observed(&obs),
        observed_fields: obs,
        origin_upstream: Some("crossref".to_string()),
        from_cache,
    };

    let (cr_arxiv_id, cr_arxiv_ver) = match cr_arxiv {
        Some((ax, av)) => (Some(ax), av),
        None => (None, None),
    };
    let version_id = if let Some(ax) = &cr_arxiv_id {
        format!("arxiv:{}", ax)
    } else if let Some(d) = &doi {
        format!("doi:{}", d)
    } else {
        format!("crossref:{}", record_id)
    };
    let label = format!(
        "{} {}",
        venue.clone().unwrap_or_else(|| "Crossref".to_string()),
        year.map(|y| y.to_string()).unwrap_or_default()
    )
    .trim()
    .to_string();

    let cand = CandidateVersion {
        version_id,
        work_id: None,
        version_type: version_type.to_string(),
        label,
        normalized_title: canonical_title_for_match(&title),
        title,
        authors,
        year,
        alt_years,
        date_type,
        date_raw,
        date_precision,
        venue,
        track,
        volume,
        number,
        pages,
        article_number,
        publisher: publisher.clone(),
        alt_publishers: publisher.into_iter().collect(),
        isbn,
        editors,
        doi,
        arxiv_id: cr_arxiv_id,
        arxiv_version: cr_arxiv_ver,
        acl_id: None,
        dblp_key: None,
        openreview_id: None,
        journal_ref: None,
        canonical_url: record_url,
        score: 0.0,
        match_track: match_track.to_string(),
        source_role: SourceRole::Registry,
        evidence_ids: vec![ev_id],
    };

    Some((cand, ev))
}

fn parse_csl_single_json(
    entry_id: &str,
    fallback_doi: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let item: Value = serde_json::from_str(body)?;
    let raw_title = item
        .get("title")
        .and_then(|t| {
            t.as_str()
                .map(|s| s.to_string())
                .or_else(|| t.as_array()?.first()?.as_str().map(|s| s.to_string()))
        })
        .unwrap_or_default();
    let title = collapse_ws(&strip_publisher_inline_tags(&raw_title));
    if title.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let doi = item
        .get("DOI")
        .and_then(|s| s.as_str())
        .and_then(normalize_doi_str)
        .or_else(|| normalize_doi_str(fallback_doi));

    let csl_type = item.get("type").and_then(|s| s.as_str()).unwrap_or("article-journal");
    let venue = pick_specific_container_title(item.get("container-title"));

    let year = item
        .pointer("/issued/date-parts/0/0")
        .or_else(|| item.pointer("/published/date-parts/0/0"))
        .or_else(|| item.pointer("/published-print/date-parts/0/0"))
        .or_else(|| item.pointer("/published-online/date-parts/0/0"))
        .and_then(|y| y.as_i64().map(|n| n as i32));

    let mut authors = Vec::new();
    let mut author_strs = Vec::new();
    if let Some(arr) = item.get("author").and_then(|a| a.as_array()) {
        for au in arr {
            let fam = au.get("family").and_then(|s| s.as_str()).unwrap_or("").trim();
            let giv = au.get("given").and_then(|s| s.as_str()).unwrap_or("").trim();
            let lit = au.get("literal").and_then(|s| s.as_str()).unwrap_or("").trim();
            let raw = if !fam.is_empty() {
                if giv.is_empty() {
                    fam.to_string()
                } else {
                    format!("{}, {}", fam, giv)
                }
            } else {
                lit.to_string()
            };
            if !raw.is_empty() {
                author_strs.push(raw.clone());
                authors.extend(parse_bibtex_authors(&raw));
            }
        }
    }

    let volume = item.get("volume").and_then(|s| s.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let number = item.get("issue").and_then(|s| s.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let pages = item.get("page").and_then(|s| s.as_str()).map(normalize_pages).filter(|s| !s.is_empty());
    let publisher = item.get("publisher").and_then(|s| s.as_str()).map(collapse_ws).filter(|s| !s.is_empty());

    let record_id = doi.clone().unwrap_or_else(|| fallback_doi.to_string());
    let record_url = Some(format!("https://doi.org/{}", record_id));

    let is_prep = doi.as_deref().map(is_preprint_doi).unwrap_or(false)
        || venue.as_deref().map(is_preprint_venue_name).unwrap_or(false);
    let track = if is_prep {
        None
    } else {
        venue.as_deref().and_then(|v| infer_venue_track(v, doi.as_deref(), None))
    };
    let version_type = if is_prep {
        "PREPRINT"
    } else if matches!(csl_type, "book" | "monograph") {
        "BOOK_FORMAL"
    } else if matches!(csl_type, "chapter") {
        "BOOK_CHAPTER_FORMAL"
    } else if csl_type.contains("journal") {
        "JOURNAL_FORMAL"
    } else {
        "CONFERENCE_FORMAL"
    };

    let mut obs = BTreeMap::new();
    obs.insert("title".to_string(), title.clone());
    if !author_strs.is_empty() {
        obs.insert("author".to_string(), author_strs.join(" and "));
    }
    if let Some(y) = year {
        obs.insert("year".to_string(), y.to_string());
    }
    if let Some(v) = &venue {
        obs.insert("venue".to_string(), v.clone());
    }
    if let Some(vol) = &volume {
        obs.insert("volume".to_string(), vol.clone());
    }
    if let Some(num) = &number {
        obs.insert("number".to_string(), num.clone());
    }
    if let Some(p) = &pages {
        obs.insert("pages".to_string(), p.clone());
    }
    if let Some(pub_s) = &publisher {
        obs.insert("publisher".to_string(), pub_s.clone());
    }
    if let Some(d) = &doi {
        obs.insert("doi".to_string(), d.clone());
    }

    let ev_id = format!("ev:{}:doi_org:{}", entry_id, record_id);
    let ev = EvidenceRecord {
        evidence_id: ev_id.clone(),
        provider: "doi_org".to_string(),
        source_role: SourceRole::Registry,
        record_id: record_id.clone(),
        record_url: record_url.clone(),
        url_label: "DOI".to_string(),
        retrieved_at: Utc::now().to_rfc3339(),
        link_state: LinkState::Read,
        snapshot_hash: hash_observed(&obs),
        observed_fields: obs,
        origin_upstream: Some("doi_org_csl".to_string()),
        from_cache,
    };

    let (ax_id, ax_ver) = match doi.as_deref().and_then(extract_arxiv_from_doi) {
        Some((a, v)) => (Some(a), v),
        None => (None, None),
    };
    let vid = if let Some(ax) = &ax_id {
        format!("arxiv:{}", ax)
    } else {
        format!("doi:{}", record_id)
    };

    let cand = CandidateVersion {
        version_id: vid,
        work_id: None,
        version_type: version_type.to_string(),
        label: format!(
            "{} {}",
            venue.clone().or_else(|| publisher.clone()).unwrap_or_else(|| "DOI.org".to_string()),
            year.map(|y| y.to_string()).unwrap_or_default()
        )
        .trim()
        .to_string(),
        normalized_title: canonical_title_for_match(&title),
        title,
        authors,
        year,
        alt_years: year.into_iter().collect(),
        date_type: Some("print".to_string()),
        date_raw: year.map(|y| y.to_string()),
        date_precision: "year".to_string(),
        venue,
        track,
        volume,
        number,
        pages,
        article_number: None,
        publisher: publisher.clone(),
        alt_publishers: publisher.into_iter().collect(),
        isbn: None,
        editors: Vec::new(),
        doi,
        arxiv_id: ax_id,
        arxiv_version: ax_ver,
        acl_id: None,
        dblp_key: None,
        openreview_id: None,
        journal_ref: None,
        canonical_url: record_url,
        score: 0.0,
        match_track: match_track.to_string(),
        source_role: SourceRole::Registry,
        evidence_ids: vec![ev_id],
    };

    Ok((vec![cand], vec![ev]))
}

fn extract_crossref_date(
    item: &Value,
) -> (Option<i32>, Vec<i32>, Option<String>, Option<String>, String) {
    let mut primary: Option<(i32, String, String, String)> = None;
    let mut all_years: Vec<i32> = Vec::new();

    for (field, dtype) in &[
        ("published-print", "print"),
        ("published-online", "online"),
        ("issued", "issue"),
        ("published-other", "other"),
        ("created", "submitted"),
    ] {
        if let Some(parts) = item
            .get(*field)
            .and_then(|o| o.get("date-parts"))
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(|p| p.as_array())
        {
            if let Some(y) = parts.first().and_then(|v| v.as_i64()) {
                let yi = y as i32;
                if *field != "created" && !all_years.contains(&yi) {
                    all_years.push(yi);
                }
                if primary.is_none() {
                    let m = parts.get(1).and_then(|v| v.as_i64());
                    let d = parts.get(2).and_then(|v| v.as_i64());
                    let (raw, prec) = match (m, d) {
                        (Some(mm), Some(dd)) => (format!("{:04}-{:02}-{:02}", y, mm, dd), "day"),
                        (Some(mm), None) => (format!("{:04}-{:02}", y, mm), "month"),
                        _ => (format!("{:04}", y), "year"),
                    };
                    primary = Some((yi, (*dtype).to_string(), raw, prec.to_string()));
                }
            }
        }
    }
    match primary {
        Some((y, dt, raw, prec)) => (Some(y), all_years, Some(dt), Some(raw), prec),
        None => (None, Vec::new(), None, None, "unknown".to_string()),
    }
}

fn parse_datacite_json(
    entry_id: &str,
    body: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(attr) = v.pointer("/data/attributes") else {
        return Ok((Vec::new(), Vec::new()));
    };
    let Some(title) = attr
        .pointer("/titles/0/title")
        .and_then(|s| s.as_str())
        .map(|s| collapse_ws(&strip_latex(s)))
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    let doi = attr
        .get("doi")
        .and_then(|d| d.as_str())
        .and_then(normalize_doi_str);
    let year = attr.get("publicationYear").and_then(|y| y.as_i64()).map(|y| y as i32);
    let publisher = attr.get("publisher").and_then(|p| p.as_str()).map(|s| s.to_string());
    let res_type = attr
        .pointer("/types/resourceTypeGeneral")
        .and_then(|s| s.as_str())
        .unwrap_or("Preprint");

    let mut authors = Vec::new();
    let mut author_strs = Vec::new();
    if let Some(creators) = attr.get("creators").and_then(|c| c.as_array()) {
        for c in creators {
            let name = c.get("name").and_then(|s| s.as_str()).unwrap_or("").trim();
            if !name.is_empty() {
                author_strs.push(name.to_string());
                authors.extend(parse_bibtex_authors(name));
            }
        }
    }

    let dc_arxiv = doi.as_deref().and_then(extract_arxiv_from_doi);
    let (arxiv_id, arxiv_version) = match dc_arxiv {
        Some((ax, av)) => (Some(ax), av),
        None => (None, None),
    };

    // Sec 2.1: DataCite registration alone NEVER proves formal peer-reviewed publication!
    let version_type = if arxiv_id.is_some()
        || doi.as_deref().map(is_preprint_doi).unwrap_or(false)
        || publisher.as_deref().map(is_preprint_venue_name).unwrap_or(false)
        || res_type.eq_ignore_ascii_case("Preprint")
    {
        "PREPRINT"
    } else {
        "UNKNOWN"
    };

    let record_id = doi.clone().unwrap_or_else(|| "datacite_record".to_string());
    let record_url = doi.as_ref().map(|d| format!("https://doi.org/{}", d));
    let mut obs = BTreeMap::new();
    obs.insert("title".to_string(), title.clone());
    if !author_strs.is_empty() {
        obs.insert("author".to_string(), author_strs.join(" and "));
    }
    if let Some(y) = year {
        obs.insert("year".to_string(), y.to_string());
    }
    if let Some(d) = &doi {
        obs.insert("doi".to_string(), d.clone());
    }
    obs.insert("resource_type".to_string(), res_type.to_string());

    let ev_id = format!("ev:{}:dc:{}", entry_id, record_id);
    let ev = EvidenceRecord {
        evidence_id: ev_id.clone(),
        provider: "datacite".to_string(),
        source_role: SourceRole::Registry,
        record_id: record_id.clone(),
        record_url: record_url.clone(),
        url_label: "DOI".to_string(),
        retrieved_at: Utc::now().to_rfc3339(),
        link_state: LinkState::IdDerived,
        snapshot_hash: hash_observed(&obs),
        observed_fields: obs,
        origin_upstream: Some("datacite".to_string()),
        from_cache,
    };

    let version_id = if let Some(ax) = &arxiv_id {
        format!("arxiv:{}", ax)
    } else {
        format!("datacite:{}", record_id)
    };

    let cand = CandidateVersion {
        version_id,
        work_id: None,
        version_type: version_type.to_string(),
        label: format!(
            "{} {}",
            publisher.clone().unwrap_or_else(|| "DataCite".to_string()),
            year.map(|y| y.to_string()).unwrap_or_default()
        ),
        normalized_title: canonical_title_for_match(&title),
        title,
        authors,
        year,
        alt_years: Vec::new(),
        date_type: Some("submitted".to_string()),
        date_raw: year.map(|y| y.to_string()),
        date_precision: "year".to_string(),
        venue: None,
        track: None,
        volume: None,
        number: None,
        pages: None,
        article_number: None,
        publisher: publisher.clone(),
        alt_publishers: publisher.into_iter().collect(),
        isbn: None,
        editors: Vec::new(),
        doi,
        arxiv_id,
        arxiv_version,
        acl_id: None,
        dblp_key: None,
        openreview_id: None,
        journal_ref: None,
        canonical_url: record_url,
        score: 0.0,
        match_track: "ID_PATH".to_string(),
        source_role: SourceRole::Registry,
        evidence_ids: vec![ev_id],
    };

    Ok((vec![cand], vec![ev]))
}

fn parse_dblp_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(hits) = v.pointer("/result/hits/hit").and_then(|h| h.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut cands = Vec::new();
    let mut evs = Vec::new();

    for (idx, h) in hits.iter().enumerate() {
        let Some(info) = h.get("info") else {
            continue;
        };
        let Some(raw_title) = info.get("title").and_then(|s| s.as_str()) else {
            continue;
        };
        let title = collapse_ws(strip_publisher_inline_tags(raw_title).trim_end_matches('.'));
        let venue = info
            .get("venue")
            .and_then(|v| {
                v.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| v.as_array()?.first()?.as_str().map(|s| s.to_string()))
            })
            .map(|s| sanitize_canonical_venue_name(&s))
            .filter(|s| !s.is_empty());
        let year = info
            .get("year")
            .and_then(|y| y.as_str())
            .and_then(|s| s.parse::<i32>().ok());
        let pages = info.get("pages").and_then(|p| p.as_str()).map(normalize_pages);
        let volume = info.get("volume").and_then(|p| p.as_str()).map(|s| s.to_string());
        let number = info.get("number").and_then(|p| p.as_str()).map(|s| s.to_string());
        let doi = info.get("doi").and_then(|d| d.as_str()).and_then(normalize_doi_str);
        let dblp_key = info.get("key").and_then(|k| k.as_str()).map(|s| s.to_string());
        let rec_url = info
            .get("url")
            .and_then(|u| u.as_str())
            .and_then(sanitize_report_record_url)
            .or_else(|| dblp_key.as_ref().map(|k| format!("https://dblp.org/rec/{}.html", k)));
        let ee_url = info.get("ee").and_then(|e| {
            e.as_str()
                .and_then(sanitize_report_record_url)
                .or_else(|| e.as_array()?.first()?.as_str().and_then(sanitize_report_record_url))
        });

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        if let Some(auth_node) = info.pointer("/authors/author") {
            let list: Vec<&Value> = if let Some(arr) = auth_node.as_array() {
                arr.iter().collect()
            } else {
                vec![auth_node]
            };
            for a in list {
                let raw_name = a
                    .get("text")
                    .and_then(|s| s.as_str())
                    .or_else(|| a.as_str())
                    .unwrap_or("");
                // Strip DBLP homonym suffixes like `0001`
                let clean_name: String = raw_name
                    .split_whitespace()
                    .filter(|tok| !tok.chars().all(|c| c.is_ascii_digit()))
                    .collect::<Vec<_>>()
                    .join(" ");
                if !clean_name.is_empty() {
                    author_strs.push(clean_name.clone());
                    authors.extend(parse_bibtex_authors(&clean_name));
                }
            }
        }

        // Distinguish CoRR / arXiv / preprint DOIs vs formal DBLP records (Sec 2.1, 5.1)
        let dblp_arxiv = doi
            .as_deref()
            .and_then(extract_arxiv_from_doi)
            .or_else(|| {
                ee_url.as_deref().and_then(|u| {
                    let tail = u.split("arxiv.org/abs/").nth(1)?.trim().trim_end_matches('/');
                    if tail.is_empty() {
                        None
                    } else {
                        Some(split_arxiv_id_and_version(tail))
                    }
                })
            });
        let (dblp_arxiv_id, dblp_arxiv_ver) = match dblp_arxiv {
            Some((ax, av)) => (Some(ax), av),
            None => (None, None),
        };
        let is_corr = dblp_arxiv_id.is_some()
            || doi.as_deref().map(is_preprint_doi).unwrap_or(false)
            || venue.as_deref().map(is_preprint_venue_name).unwrap_or(false)
            || dblp_key
                .as_deref()
                .map(|k| k.starts_with("journals/corr/"))
                .unwrap_or(false);

        let pub_type = info.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let track = if is_corr {
            None
        } else {
            venue
                .as_deref()
                .and_then(|vn| infer_venue_track(vn, doi.as_deref(), None))
        };

        let version_type = if is_corr {
            "PREPRINT"
        } else if pub_type.contains("Journal") {
            "JOURNAL_FORMAL"
        } else if track.as_deref() == Some("Workshop") {
            "WORKSHOP"
        } else {
            "CONFERENCE_FORMAL"
        };

        let record_id = dblp_key.clone().unwrap_or_else(|| format!("dblp_{}", idx));
        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        if !author_strs.is_empty() {
            obs.insert("author".to_string(), author_strs.join(" and "));
        }
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(vn) = &venue {
            obs.insert("venue".to_string(), vn.clone());
        }
        if let Some(p) = &pages {
            obs.insert("pages".to_string(), p.clone());
        }
        if let Some(d) = &doi {
            obs.insert("doi".to_string(), d.clone());
        }
        if let Some(ee) = &ee_url {
            obs.insert("ee".to_string(), ee.clone());
        }

        let ev_id = format!("ev:{}:dblp:{}", entry_id, record_id.replace('/', "_"));
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "dblp".to_string(),
            source_role: SourceRole::Index,
            record_id: record_id.clone(),
            record_url: rec_url.clone(),
            url_label: "DBLP".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::Read,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream: Some("dblp".to_string()),
            from_cache,
        };

        let version_id = if let Some(ax) = &dblp_arxiv_id {
            format!("arxiv:{}", ax)
        } else if let Some(d) = &doi {
            format!("doi:{}", d)
        } else {
            format!("dblp:{}", record_id)
        };

        cands.push(CandidateVersion {
            version_id,
            work_id: None,
            version_type: version_type.to_string(),
            label: format!(
                "{} {}",
                venue.clone().unwrap_or_else(|| "DBLP".to_string()),
                year.map(|y| y.to_string()).unwrap_or_default()
            ),
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years: Vec::new(),
            date_type: Some("print".to_string()),
            date_raw: year.map(|y| y.to_string()),
            date_precision: "year".to_string(),
            venue,
            track,
            volume,
            number,
            pages,
            article_number: None,
            publisher: None,
            alt_publishers: Vec::new(),
            isbn: None,
            editors: Vec::new(),
            doi,
            arxiv_id: dblp_arxiv_id,
            arxiv_version: dblp_arxiv_ver,
            acl_id: None,
            dblp_key,
            openreview_id: None,
            journal_ref: None,
            canonical_url: ee_url.or(rec_url),
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Index,
            evidence_ids: vec![ev_id],
        });
        evs.push(ev);
    }

    Ok((cands, evs))
}

fn parse_arxiv_atom_xml(
    entry_id: &str,
    xml: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let mut cands = Vec::new();
    let mut evs = Vec::new();

    // Split Atom `<entry>...</entry>` blocks cleanly
    for (idx, chunk) in xml.split("<entry>").skip(1).enumerate() {
        let Some(end_idx) = chunk.find("</entry>") else {
            continue;
        };
        let entry_xml = &chunk[..end_idx];

        let Some(id_url) = extract_xml_tag(entry_xml, "id") else {
            continue;
        };
        let Some(raw_title) = extract_xml_tag(entry_xml, "title") else {
            continue;
        };
        let title = collapse_ws(&raw_title);
        // arXiv returns an error entry with title "Error" on malformed IDs
        if title.eq_ignore_ascii_case("error") || !id_url.contains("arxiv.org/abs/") {
            continue;
        }

        let id_tail = id_url
            .split("arxiv.org/abs/")
            .nth(1)
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
        let (base_id, ver_opt) = split_arxiv_id_and_version(id_tail);
        if base_id.is_empty() {
            continue;
        }

        let published = extract_xml_tag(entry_xml, "published");
        let updated = extract_xml_tag(entry_xml, "updated");
        let arxiv_doi = extract_xml_tag(entry_xml, "arxiv:doi").and_then(|d| normalize_doi_str(&d));
        let journal_ref = extract_xml_tag(entry_xml, "arxiv:journal_ref").map(|s| collapse_ws(&s));

        let year = published
            .as_deref()
            .and_then(|p| p.get(0..4))
            .and_then(|y| y.parse::<i32>().ok());

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        for a_chunk in entry_xml.split("<author>").skip(1) {
            if let Some(a_end) = a_chunk.find("</author>") {
                if let Some(name) = extract_xml_tag(&a_chunk[..a_end], "name") {
                    let clean_n = collapse_ws(&name);
                    if !clean_n.is_empty() {
                        author_strs.push(clean_n.clone());
                        authors.extend(parse_bibtex_authors(&clean_n));
                    }
                }
            }
        }

        let canonical_abs = format!("https://arxiv.org/abs/{}", base_id);
        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        obs.insert("author".to_string(), author_strs.join(" and "));
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(p) = &published {
            obs.insert("submitted_date".to_string(), p.clone());
        }
        if let Some(u) = &updated {
            obs.insert("revised_date".to_string(), u.clone());
        }
        if let Some(v) = &ver_opt {
            obs.insert("arxiv_version".to_string(), v.clone());
        }
        if let Some(jr) = &journal_ref {
            obs.insert("journal_ref".to_string(), jr.clone());
        }
        if let Some(d) = &arxiv_doi {
            obs.insert("related_formal_doi".to_string(), d.clone());
        }

        let ev_id = format!("ev:{}:arxiv:{}_{}", entry_id, base_id, idx);
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "arxiv".to_string(),
            source_role: SourceRole::Direct,
            record_id: match &ver_opt {
                Some(v) => format!("{}{}", base_id, v),
                None => base_id.clone(),
            },
            record_url: Some(canonical_abs.clone()),
            url_label: "PREPRINT".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::Read,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream: Some("arxiv".to_string()),
            from_cache,
        };

        let label = match &ver_opt {
            Some(v) => format!(
                "arXiv {} ({})",
                year.map(|y| y.to_string()).unwrap_or_default(),
                v
            ),
            None => format!("arXiv {}", year.map(|y| y.to_string()).unwrap_or_default()),
        };

        cands.push(CandidateVersion {
            version_id: format!("arxiv:{}", base_id),
            work_id: None,
            version_type: "PREPRINT".to_string(),
            label,
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years: Vec::new(),
            date_type: Some("submitted".to_string()),
            date_raw: updated.or(published),
            date_precision: "day".to_string(),
            venue: Some("arXiv".to_string()),
            track: None,
            volume: None,
            number: None,
            pages: None,
            article_number: None,
            publisher: Some("arXiv".to_string()),
            alt_publishers: vec!["arXiv".to_string()],
            isbn: None,
            editors: Vec::new(),
            doi: arxiv_doi.filter(|d| is_preprint_doi(d)),
            arxiv_id: Some(base_id),
            arxiv_version: ver_opt,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref,
            canonical_url: Some(canonical_abs),
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Direct,
            evidence_ids: vec![ev_id],
        });
        evs.push(ev);
    }

    Ok((cands, evs))
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{}", tag);
    let close = format!("</{}>", tag);
    let start_tag = xml.find(&open)?;
    let after_open = xml[start_tag..].find('>')? + start_tag + 1;
    let end_tag = xml[after_open..].find(&close)? + after_open;
    let raw = &xml[after_open..end_tag];
    Some(
        raw.replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'"),
    )
}

fn split_arxiv_id_and_version(id_tail: &str) -> (String, Option<String>) {
    if let Some(v_pos) = id_tail.rfind('v') {
        let suffix = &id_tail[v_pos + 1..];
        if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            return (
                id_tail[..v_pos].to_string(),
                Some(id_tail[v_pos..].to_string()),
            );
        }
    }
    (id_tail.to_string(), None)
}

fn parse_openalex_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(results) = v.get("results").and_then(|r| r.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut cands = Vec::new();
    let mut evs = Vec::new();

    for (idx, item) in results.iter().enumerate() {
        let Some(title) = item
            .get("title")
            .or_else(|| item.get("display_name"))
            .and_then(|s| s.as_str())
            .map(|s| collapse_ws(&strip_publisher_inline_tags(s)))
        else {
            continue;
        };
        let oa_id = item
            .get("id")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim_start_matches("https://openalex.org/")
            .to_string();
        let doi = item
            .get("doi")
            .and_then(|s| s.as_str())
            .and_then(normalize_doi_str);
        let year = item
            .get("publication_year")
            .and_then(|y| y.as_i64())
            .map(|y| y as i32);
        let pub_date = item
            .get("publication_date")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());
        let venue = item
            .pointer("/primary_location/source/display_name")
            .and_then(|s| s.as_str())
            .map(sanitize_canonical_venue_name)
            .filter(|s| !s.is_empty());
        let oa_type = item.get("type").and_then(|s| s.as_str()).unwrap_or("");

        let first_page = item.pointer("/biblio/first_page").and_then(|s| s.as_str());
        let last_page = item.pointer("/biblio/last_page").and_then(|s| s.as_str());
        let pages = match (first_page, last_page) {
            (Some(f), Some(l)) if f != l => Some(format!("{}-{}", f, l)),
            (Some(f), _) => Some(f.to_string()),
            _ => None,
        };
        let volume = item
            .pointer("/biblio/volume")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());
        let number = item
            .pointer("/biblio/issue")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        if let Some(auths) = item.get("authorships").and_then(|a| a.as_array()) {
            for au in auths {
                if let Some(dn) = au.pointer("/author/display_name").and_then(|s| s.as_str()) {
                    author_strs.push(dn.to_string());
                    authors.extend(parse_bibtex_authors(dn));
                }
            }
        }

        let oa_arxiv = doi.as_deref().and_then(extract_arxiv_from_doi).or_else(|| {
            let lurl = item
                .pointer("/primary_location/landing_page_url")
                .and_then(|u| u.as_str())?;
            let tail = lurl.split("arxiv.org/abs/").nth(1)?.trim().trim_end_matches('/');
            if tail.is_empty() {
                None
            } else {
                Some(split_arxiv_id_and_version(tail))
            }
        });
        let (oa_arxiv_id, oa_arxiv_ver) = match oa_arxiv {
            Some((ax, av)) => (Some(ax), av),
            None => (None, None),
        };

        let is_preprint = oa_type == "preprint"
            || oa_type == "posted-content"
            || oa_arxiv_id.is_some()
            || doi.as_deref().map(is_preprint_doi).unwrap_or(false)
            || venue.as_deref().map(is_preprint_venue_name).unwrap_or(false);

        let track = if is_preprint {
            None
        } else {
            venue
                .as_deref()
                .and_then(|vn| infer_venue_track(vn, doi.as_deref(), None))
        };

        let version_type = if is_preprint {
            "PREPRINT"
        } else if matches!(oa_type, "book" | "monograph") {
            "BOOK_FORMAL"
        } else if oa_type == "book-chapter" {
            "BOOK_CHAPTER_FORMAL"
        } else if oa_type == "article" {
            "JOURNAL_FORMAL"
        } else {
            "CONFERENCE_FORMAL"
        };

        let landing_url = item
            .pointer("/primary_location/landing_page_url")
            .and_then(|u| u.as_str())
            .and_then(sanitize_report_record_url)
            .or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{}", d)));

        // Sec 7.3: Track upstream registry so OpenAlex mirroring Crossref isn't counted as an independent proof!
        let origin_upstream = if doi.is_some() {
            Some("crossref".to_string())
        } else {
            Some("openalex".to_string())
        };

        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        if !author_strs.is_empty() {
            obs.insert("author".to_string(), author_strs.join(" and "));
        }
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(vn) = &venue {
            obs.insert("venue".to_string(), vn.clone());
        }
        if let Some(p) = &pages {
            obs.insert("pages".to_string(), p.clone());
        }
        if let Some(d) = &doi {
            obs.insert("doi".to_string(), d.clone());
        }

        let rec_id = if oa_id.is_empty() {
            format!("oa_{}", idx)
        } else {
            oa_id
        };
        let ev_id = format!("ev:{}:oa:{}", entry_id, rec_id);
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "openalex".to_string(),
            source_role: SourceRole::Index,
            record_id: rec_id.clone(),
            record_url: landing_url.clone(),
            url_label: "PAPER_PAGE".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::IdDerived,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream,
            from_cache,
        };

        let version_id = if let Some(ax) = &oa_arxiv_id {
            format!("arxiv:{}", ax)
        } else if let Some(d) = &doi {
            format!("doi:{}", d)
        } else {
            format!("openalex:{}", rec_id)
        };

        cands.push(CandidateVersion {
            version_id,
            work_id: None,
            version_type: version_type.to_string(),
            label: format!(
                "{} {}",
                venue.clone().unwrap_or_else(|| "OpenAlex".to_string()),
                year.map(|y| y.to_string()).unwrap_or_default()
            ),
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years: Vec::new(),
            date_type: Some("print".to_string()),
            date_raw: pub_date,
            date_precision: "day".to_string(),
            venue,
            track,
            volume,
            number,
            pages,
            article_number: None,
            publisher: item
                .pointer("/primary_location/source/host_organization_name")
                .and_then(|s| s.as_str())
                .map(|s| collapse_ws(s)),
            alt_publishers: item
                .pointer("/primary_location/source/host_organization_name")
                .and_then(|s| s.as_str())
                .map(|s| vec![collapse_ws(s)])
                .unwrap_or_default(),
            isbn: None,
            editors: Vec::new(),
            doi,
            arxiv_id: oa_arxiv_id,
            arxiv_version: oa_arxiv_ver,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: landing_url,
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Index,
            evidence_ids: vec![ev_id],
        });
        evs.push(ev);
    }

    Ok((cands, evs))
}

fn parse_s2_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(data) = v.get("data").and_then(|d| d.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut cands = Vec::new();
    let mut evs = Vec::new();
    for (idx, item) in data.iter().enumerate() {
        let Some(title) = item.get("title").and_then(|s| s.as_str()).map(collapse_ws) else {
            continue;
        };
        let paper_id = item
            .get("paperId")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let year = item.get("year").and_then(|y| y.as_i64()).map(|y| y as i32);
        let venue = item
            .pointer("/publicationVenue/name")
            .or_else(|| item.get("venue"))
            .and_then(|s| s.as_str())
            .map(sanitize_canonical_venue_name)
            .filter(|s| !s.trim().is_empty());

        let doi = item
            .pointer("/externalIds/DOI")
            .and_then(|s| s.as_str())
            .and_then(normalize_doi_str);
        let mut arxiv_id = item
            .pointer("/externalIds/ArXiv")
            .and_then(|s| s.as_str())
            .map(|s| split_arxiv_id_and_version(s.trim()).0)
            .filter(|s| !s.is_empty());
        let mut s2_arxiv_ver: Option<String> = None;
        if let Some((ax_from_doi, av_from_doi)) = doi.as_deref().and_then(extract_arxiv_from_doi) {
            if arxiv_id.is_none() {
                arxiv_id = Some(ax_from_doi);
            }
            s2_arxiv_ver = av_from_doi;
        }
        let acl_id = item
            .pointer("/externalIds/ACL")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());
        let dblp_key = item
            .pointer("/externalIds/DBLP")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        if let Some(arr) = item.get("authors").and_then(|a| a.as_array()) {
            for a in arr {
                if let Some(n) = a.get("name").and_then(|s| s.as_str()) {
                    author_strs.push(n.to_string());
                    authors.extend(parse_bibtex_authors(n));
                }
            }
        }

        let s2_url = item
            .get("url")
            .and_then(|u| u.as_str())
            .and_then(sanitize_report_record_url);

        let s2_doi_is_preprint = doi.as_deref().map(is_preprint_doi).unwrap_or(false);
        let s2_venue_is_preprint = venue.as_deref().map(is_preprint_venue_name).unwrap_or(false);
        let is_preprint = s2_doi_is_preprint
            || s2_venue_is_preprint
            || (doi.is_none() && acl_id.is_none() && arxiv_id.is_some() && venue.is_none());

        let rec_id = if paper_id.is_empty() {
            format!("s2_{}", idx)
        } else {
            paper_id
        };
        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        if !author_strs.is_empty() {
            obs.insert("author".to_string(), author_strs.join(" and "));
        }
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(d) = &doi {
            obs.insert("doi".to_string(), d.clone());
        }

        let ev_id = format!("ev:{}:s2:{}", entry_id, rec_id);
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "semantic_scholar".to_string(),
            source_role: SourceRole::Index,
            record_id: rec_id.clone(),
            record_url: s2_url.clone(),
            url_label: "PAPER_PAGE".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::IdDerived,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream: doi.as_ref().map(|_| "crossref".to_string()),
            from_cache,
        };

        let version_id = if is_preprint {
            if let Some(ax) = &arxiv_id {
                format!("arxiv:{}", ax)
            } else if let Some(d) = &doi {
                format!("doi:{}", d)
            } else {
                format!("s2:{}", rec_id)
            }
        } else if let Some(ac) = &acl_id {
            format!("acl:{}", ac)
        } else if let Some(d) = &doi {
            format!("doi:{}", d)
        } else if let Some(ax) = &arxiv_id {
            format!("arxiv:{}", ax)
        } else {
            format!("s2:{}", rec_id)
        };

        let track = if is_preprint {
            None
        } else {
            venue
                .as_deref()
                .and_then(|vn| infer_venue_track(vn, doi.as_deref(), acl_id.as_deref()))
        };

        cands.push(CandidateVersion {
            version_id,
            work_id: None,
            version_type: if is_preprint {
                "PREPRINT"
            } else {
                "CONFERENCE_FORMAL"
            }
            .to_string(),
            label: format!(
                "{} {}",
                venue.clone().unwrap_or_else(|| "Semantic Scholar".to_string()),
                year.map(|y| y.to_string()).unwrap_or_default()
            ),
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years: Vec::new(),
            date_type: Some("print".to_string()),
            date_raw: year.map(|y| y.to_string()),
            date_precision: "year".to_string(),
            venue,
            track,
            volume: None,
            number: None,
            pages: None,
            article_number: None,
            publisher: None,
            alt_publishers: Vec::new(),
            isbn: None,
            editors: Vec::new(),
            doi,
            arxiv_id,
            arxiv_version: s2_arxiv_ver,
            acl_id,
            dblp_key,
            openreview_id: None,
            journal_ref: None,
            canonical_url: s2_url,
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Index,
            evidence_ids: vec![ev_id],
        });
        evs.push(ev);
    }

    Ok((cands, evs))
}

fn parse_ieee_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(articles) = v.get("articles").and_then(|a| a.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut cands = Vec::new();
    let mut evs = Vec::new();
    for (idx, art) in articles.iter().enumerate() {
        let Some(title) = art.get("title").and_then(|s| s.as_str()).map(collapse_ws) else {
            continue;
        };
        let art_num = art
            .get("article_number")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let doi = art.get("doi").and_then(|s| s.as_str()).and_then(normalize_doi_str);
        let year = art
            .get("publication_year")
            .and_then(|y| y.as_i64())
            .map(|y| y as i32);
        let venue = art
            .get("publication_title")
            .and_then(|s| s.as_str())
            .map(sanitize_canonical_venue_name)
            .filter(|s| !s.is_empty());
        let sp = art.get("start_page").and_then(|s| s.as_str());
        let ep = art.get("end_page").and_then(|s| s.as_str());
        let pages = match (sp, ep) {
            (Some(s), Some(e)) if !s.is_empty() && !e.is_empty() => Some(format!("{}-{}", s, e)),
            _ => None,
        };
        let html_url = art
            .get("html_url")
            .and_then(|s| s.as_str())
            .and_then(sanitize_report_record_url)
            .or_else(|| {
                if !art_num.is_empty() {
                    Some(format!("https://ieeexplore.ieee.org/document/{}", art_num))
                } else {
                    None
                }
            });

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        if let Some(arr) = art.pointer("/authors/authors").and_then(|a| a.as_array()) {
            for a in arr {
                if let Some(n) = a.get("full_name").and_then(|s| s.as_str()) {
                    author_strs.push(n.to_string());
                    authors.extend(parse_bibtex_authors(n));
                }
            }
        }

        let rec_id = if !art_num.is_empty() {
            art_num
        } else {
            format!("ieee_{}", idx)
        };
        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        if !author_strs.is_empty() {
            obs.insert("author".to_string(), author_strs.join(" and "));
        }
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(vn) = &venue {
            obs.insert("booktitle".to_string(), vn.clone());
        }
        if let Some(p) = &pages {
            obs.insert("pages".to_string(), p.clone());
        }
        if let Some(d) = &doi {
            obs.insert("doi".to_string(), d.clone());
        }

        let ev_id = format!("ev:{}:ieee:{}", entry_id, rec_id);
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "ieee".to_string(),
            source_role: SourceRole::Direct,
            record_id: rec_id.clone(),
            record_url: html_url.clone(),
            url_label: "PAPER_PAGE".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::Read,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream: Some("ieee_xplore".to_string()),
            from_cache,
        };

        let track = venue
            .as_deref()
            .and_then(|vn| infer_venue_track(vn, doi.as_deref(), None));

        cands.push(CandidateVersion {
            version_id: doi
                .as_ref()
                .map(|d| format!("doi:{}", d))
                .unwrap_or_else(|| format!("ieee:{}", rec_id)),
            work_id: None,
            version_type: if track.as_deref() == Some("Workshop") {
                "WORKSHOP"
            } else {
                "CONFERENCE_FORMAL"
            }
            .to_string(),
            label: format!(
                "{} {}",
                venue.clone().unwrap_or_else(|| "IEEE Xplore".to_string()),
                year.map(|y| y.to_string()).unwrap_or_default()
            ),
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years: Vec::new(),
            date_type: Some("print".to_string()),
            date_raw: year.map(|y| y.to_string()),
            date_precision: "year".to_string(),
            venue,
            track,
            volume: art.get("volume").and_then(|s| s.as_str()).map(|s| s.to_string()),
            number: art.get("issue").and_then(|s| s.as_str()).map(|s| s.to_string()),
            pages,
            article_number: None,
            publisher: Some("IEEE".to_string()),
            alt_publishers: vec!["IEEE".to_string()],
            isbn: None,
            editors: Vec::new(),
            doi,
            arxiv_id: None,
            arxiv_version: None,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: html_url,
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Direct,
            evidence_ids: vec![ev_id],
        });
        evs.push(ev);
    }

    Ok((cands, evs))
}

fn parse_open_library_search_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(docs) = v.get("docs").and_then(|d| d.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut raw_cands: Vec<(u64, bool, CandidateVersion, EvidenceRecord)> = Vec::new();

    for (idx, doc) in docs.iter().enumerate() {
        let Some(base_t) = doc
            .get("title")
            .and_then(|s| s.as_str())
            .map(|s| collapse_ws(&strip_publisher_inline_tags(s)))
        else {
            continue;
        };
        if base_t.is_empty() {
            continue;
        }
        let sub_opt = doc
            .get("subtitle")
            .and_then(|s| s.as_str())
            .map(|s| collapse_ws(&strip_publisher_inline_tags(s)))
            .filter(|s| !s.is_empty());
        let title = match sub_opt {
            Some(sub) if !base_t.to_lowercase().contains(&sub.to_lowercase()) => {
                format!("{}: {}", base_t.trim_end_matches(':').trim(), sub)
            }
            _ => base_t,
        };

        let ol_key = doc
            .get("key")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim_start_matches("/works/")
            .trim_matches('/')
            .to_string();
        let rec_id = if ol_key.is_empty() {
            format!("ol_{}", idx)
        } else {
            ol_key.clone()
        };
        let rec_url = if !ol_key.is_empty() {
            Some(format!("https://openlibrary.org/works/{}", ol_key))
        } else {
            None
        };

        let edition_count = doc
            .get("edition_count")
            .and_then(|e| e.as_u64())
            .unwrap_or(1);

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        if let Some(arr) = doc.get("author_name").and_then(|a| a.as_array()) {
            for a in arr {
                if let Some(n) = a.as_str() {
                    let clean = collapse_ws(n);
                    if !clean.is_empty() {
                        author_strs.push(clean.clone());
                        authors.extend(parse_bibtex_authors(&clean));
                    }
                }
            }
        }

        let first_year = doc
            .get("first_publish_year")
            .and_then(|y| y.as_i64())
            .map(|y| y as i32)
            .filter(|&y| (1400..=2100).contains(&y));
        let mut alt_years: Vec<i32> = doc
            .get("publish_year")
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_i64().map(|y| y as i32))
            .filter(|&y| (1400..=2100).contains(&y))
            .collect();
        if let Some(fy) = first_year {
            alt_years.push(fy);
        }
        alt_years.sort_unstable();
        alt_years.dedup();
        let year = first_year.or_else(|| alt_years.first().copied());

        // Collect ALL edition publishers in `doc["publisher"]`, preferring non-POD academic/original publishers first!
        let mut alt_publishers: Vec<String> = Vec::new();
        if let Some(arr) = doc.get("publisher").and_then(|a| a.as_array()) {
            for p_val in arr {
                if let Some(ps) = p_val.as_str() {
                    let clean_p = collapse_ws(ps);
                    if !clean_p.is_empty()
                        && !alt_publishers
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(&clean_p))
                    {
                        alt_publishers.push(clean_p);
                    }
                }
            }
        }
        let non_pod_pub = alt_publishers
            .iter()
            .find(|p| !is_pod_or_facsimile_reprint_publisher(p))
            .cloned();
        let is_pod_only = !alt_publishers.is_empty() && non_pod_pub.is_none();
        let publisher = non_pod_pub.or_else(|| alt_publishers.first().cloned());

        let isbn = doc
            .get("isbn")
            .and_then(|a| a.as_array())
            .map(|arr| {
                let mut list = Vec::new();
                for x in arr.iter().take(24) {
                    if let Some(s) = x.as_str() {
                        let clean: String =
                            s.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
                        if !clean.is_empty() && !list.contains(&clean) {
                            list.push(clean);
                        }
                    }
                }
                list.join(",")
            })
            .filter(|s| !s.is_empty());

        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        if !author_strs.is_empty() {
            obs.insert("author".to_string(), author_strs.join(" and "));
        }
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if alt_years.len() > 1 {
            obs.insert(
                "edition_years".to_string(),
                alt_years
                    .iter()
                    .take(20)
                    .map(|y| y.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        if let Some(p) = &publisher {
            obs.insert("publisher".to_string(), p.clone());
        }
        if alt_publishers.len() > 1 {
            obs.insert(
                "edition_publishers".to_string(),
                alt_publishers
                    .iter()
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
        }
        if let Some(ib) = &isbn {
            obs.insert("isbn".to_string(), ib.clone());
        }

        let ev_id = format!("ev:{}:ol:{}", entry_id, rec_id);
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "open_library".to_string(),
            source_role: SourceRole::Registry,
            record_id: rec_id.clone(),
            record_url: rec_url.clone(),
            url_label: "PAPER_PAGE".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::Read,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream: Some("open_library".to_string()),
            from_cache,
        };

        let version_id = format!("openlibrary:{}", rec_id);

        let cand = CandidateVersion {
            version_id,
            work_id: None,
            version_type: "BOOK_FORMAL".to_string(),
            label: format!(
                "{} {}",
                publisher.clone().unwrap_or_else(|| "Open Library".to_string()),
                year.map(|y| y.to_string()).unwrap_or_default()
            )
            .trim()
            .to_string(),
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years,
            date_type: Some("print".to_string()),
            date_raw: year.map(|y| y.to_string()),
            date_precision: "year".to_string(),
            venue: None,
            track: None,
            volume: None,
            number: None,
            pages: None,
            article_number: None,
            publisher,
            alt_publishers,
            isbn,
            editors: Vec::new(),
            doi: None,
            arxiv_id: None,
            arxiv_version: None,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: rec_url,
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Registry,
            evidence_ids: vec![ev_id],
        };
        raw_cands.push((edition_count, is_pod_only, cand, ev));
    }

    // Prioritize multi-edition canonical library works over single-edition modern POD facsimile stubs!
    raw_cands.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| a.2.year.unwrap_or(9999).cmp(&b.2.year.unwrap_or(9999)))
    });

    // Aggregate duplicate Open Library work docs of the exact same book+author into one Work-Edition timeline!
    let mut cands: Vec<CandidateVersion> = Vec::new();
    let mut evs: Vec<EvidenceRecord> = Vec::new();
    for (_ed_cnt, _is_pod, cand, ev) in raw_cands {
        evs.push(ev);
        let core_cand_t = strip_book_series_descriptors(&cand.title);
        if let Some(existing) = cands.iter_mut().find(|m| {
            let core_m_t = strip_book_series_descriptors(&m.title);
            title_similarity(&core_m_t, &core_cand_t) >= 0.92
                && (m.authors.is_empty()
                    || cand.authors.is_empty()
                    || author_sequence_f1(&m.authors, &cand.authors) >= 0.65)
        }) {
            for &y in &cand.alt_years {
                if !existing.alt_years.contains(&y) {
                    existing.alt_years.push(y);
                }
            }
            if let Some(cy) = cand.year {
                if !existing.alt_years.contains(&cy) {
                    existing.alt_years.push(cy);
                }
                if existing.year.map(|ey| cy < ey).unwrap_or(true)
                    && !cand
                        .publisher
                        .as_deref()
                        .map(is_pod_or_facsimile_reprint_publisher)
                        .unwrap_or(false)
                {
                    existing.year = Some(cy);
                }
            }
            existing.alt_years.sort_unstable();
            existing.alt_years.dedup();
            for p in &cand.alt_publishers {
                if !existing
                    .alt_publishers
                    .iter()
                    .any(|ep| ep.eq_ignore_ascii_case(p))
                {
                    existing.alt_publishers.push(p.clone());
                }
            }
            if existing
                .publisher
                .as_deref()
                .map(is_pod_or_facsimile_reprint_publisher)
                .unwrap_or(true)
            {
                if let Some(good_p) = cand
                    .alt_publishers
                    .iter()
                    .find(|p| !is_pod_or_facsimile_reprint_publisher(p))
                {
                    existing.publisher = Some(good_p.clone());
                }
            }
            if let Some(cand_isbn) = &cand.isbn {
                let mut merged_isbns: Vec<String> = existing
                    .isbn
                    .as_deref()
                    .unwrap_or("")
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect();
                for part in cand_isbn.split(',').filter(|s| !s.is_empty()) {
                    if !merged_isbns.iter().any(|e| e.eq_ignore_ascii_case(part))
                        && merged_isbns.len() < 32
                    {
                        merged_isbns.push(part.to_string());
                    }
                }
                if !merged_isbns.is_empty() {
                    existing.isbn = Some(merged_isbns.join(","));
                }
            }
            for eid in &cand.evidence_ids {
                if !existing.evidence_ids.contains(eid) {
                    existing.evidence_ids.push(eid.clone());
                }
            }
        } else {
            cands.push(cand);
        }
    }
    cands.truncate(6);

    Ok((cands, evs))
}

fn parse_europe_pmc_json(
    entry_id: &str,
    body: &str,
    match_track: &str,
    from_cache: bool,
) -> Result<(Vec<CandidateVersion>, Vec<EvidenceRecord>)> {
    let v: Value = serde_json::from_str(body)?;
    let Some(results) = v.pointer("/resultList/result").and_then(|r| r.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut cands = Vec::new();
    let mut evs = Vec::new();

    for (idx, item) in results.iter().enumerate() {
        let Some(raw_title) = item.get("title").and_then(|s| s.as_str()) else {
            continue;
        };
        let title = collapse_ws(strip_publisher_inline_tags(raw_title).trim_end_matches('.'));
        if title.is_empty() {
            continue;
        }

        let pmid = item.get("pmid").and_then(|s| s.as_str()).map(|s| s.to_string());
        let pmcid = item.get("pmcid").and_then(|s| s.as_str()).map(|s| s.to_string());
        let doi = item
            .get("doi")
            .and_then(|s| s.as_str())
            .and_then(normalize_doi_str);

        let year = item
            .get("pubYear")
            .and_then(|y| y.as_str().and_then(|s| s.parse::<i32>().ok()).or_else(|| y.as_i64().map(|n| n as i32)));
        let mut alt_years = Vec::new();
        if let Some(y) = year {
            alt_years.push(y);
        }
        for df in &["firstPublicationDate", "electronicPublicationDate"] {
            if let Some(ds) = item.get(*df).and_then(|s| s.as_str()) {
                if let Some(dy) = ds.get(0..4).and_then(|y| y.parse::<i32>().ok()) {
                    if !alt_years.contains(&dy) {
                        alt_years.push(dy);
                    }
                }
            }
        }

        let venue = item
            .pointer("/journalInfo/journal/title")
            .or_else(|| item.get("journalTitle"))
            .and_then(|s| s.as_str())
            .map(sanitize_canonical_venue_name)
            .filter(|s| !s.is_empty());

        let volume = item
            .pointer("/journalInfo/volume")
            .or_else(|| item.get("journalVolume"))
            .and_then(|s| s.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let number = item
            .pointer("/journalInfo/issue")
            .or_else(|| item.get("issue"))
            .and_then(|s| s.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let pages = item
            .get("pageInfo")
            .and_then(|s| s.as_str())
            .map(normalize_pages)
            .filter(|s| !s.is_empty());

        let mut authors = Vec::new();
        let mut author_strs = Vec::new();
        if let Some(arr) = item.pointer("/authorList/author").and_then(|a| a.as_array()) {
            for au in arr {
                let fam = au.get("lastName").and_then(|s| s.as_str()).unwrap_or("").trim();
                let giv = au
                    .get("firstName")
                    .or_else(|| au.get("initials"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .trim();
                let full = au.get("fullName").and_then(|s| s.as_str()).unwrap_or("").trim();
                let raw = if !fam.is_empty() {
                    if giv.is_empty() {
                        fam.to_string()
                    } else {
                        format!("{}, {}", fam, giv)
                    }
                } else {
                    full.to_string()
                };
                if !raw.is_empty() {
                    author_strs.push(raw.clone());
                    authors.extend(parse_bibtex_authors(&raw));
                }
            }
        } else if let Some(astr) = item.get("authorString").and_then(|s| s.as_str()) {
            for part in astr.trim_end_matches('.').split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    author_strs.push(p.to_string());
                    authors.extend(parse_bibtex_authors(p));
                }
            }
        }

        let epmc_arxiv = doi.as_deref().and_then(extract_arxiv_from_doi);
        let (epmc_arxiv_id, epmc_arxiv_ver) = match epmc_arxiv {
            Some((ax, av)) => (Some(ax), av),
            None => (None, None),
        };
        let pub_type = item.get("pubType").and_then(|s| s.as_str()).unwrap_or("");
        let is_preprint = pub_type.to_ascii_lowercase().contains("preprint")
            || item.get("source").and_then(|s| s.as_str()) == Some("PPR")
            || epmc_arxiv_id.is_some()
            || doi.as_deref().map(is_preprint_doi).unwrap_or(false)
            || venue.as_deref().map(is_preprint_venue_name).unwrap_or(false);

        let rec_id = pmid
            .clone()
            .or_else(|| pmcid.clone())
            .or_else(|| doi.clone())
            .unwrap_or_else(|| format!("epmc_{}", idx));
        let rec_url = if let Some(pm) = &pmid {
            Some(format!("https://europepmc.org/article/MED/{}", pm))
        } else if let Some(d) = &doi {
            Some(format!("https://doi.org/{}", d))
        } else {
            None
        };

        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), title.clone());
        if !author_strs.is_empty() {
            obs.insert("author".to_string(), author_strs.join(" and "));
        }
        if let Some(y) = year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(vn) = &venue {
            obs.insert("journal".to_string(), vn.clone());
        }
        if let Some(vol) = &volume {
            obs.insert("volume".to_string(), vol.clone());
        }
        if let Some(num) = &number {
            obs.insert("number".to_string(), num.clone());
        }
        if let Some(p) = &pages {
            obs.insert("pages".to_string(), p.clone());
        }
        if let Some(d) = &doi {
            obs.insert("doi".to_string(), d.clone());
        }
        if let Some(pm) = &pmid {
            obs.insert("pmid".to_string(), pm.clone());
        }

        let ev_id = format!("ev:{}:epmc:{}", entry_id, rec_id);
        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "europe_pmc".to_string(),
            source_role: SourceRole::Index,
            record_id: rec_id.clone(),
            record_url: rec_url.clone(),
            url_label: "PAPER_PAGE".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::Read,
            snapshot_hash: hash_observed(&obs),
            observed_fields: obs,
            origin_upstream: Some("pubmed_europepmc".to_string()),
            from_cache,
        };

        let version_id = if let Some(ax) = &epmc_arxiv_id {
            format!("arxiv:{}", ax)
        } else if let Some(d) = &doi {
            format!("doi:{}", d)
        } else {
            format!("pmid:{}", rec_id)
        };

        cands.push(CandidateVersion {
            version_id,
            work_id: None,
            version_type: if is_preprint {
                "PREPRINT".to_string()
            } else {
                "JOURNAL_FORMAL".to_string()
            },
            label: format!(
                "{} {}",
                venue.clone().unwrap_or_else(|| "PubMed/EuropePMC".to_string()),
                year.map(|y| y.to_string()).unwrap_or_default()
            ),
            normalized_title: canonical_title_for_match(&title),
            title,
            authors,
            year,
            alt_years,
            date_type: Some("print".to_string()),
            date_raw: year.map(|y| y.to_string()),
            date_precision: "year".to_string(),
            venue,
            track: if is_preprint { None } else { Some("Journal".to_string()) },
            volume,
            number,
            pages,
            article_number: None,
            publisher: None,
            alt_publishers: Vec::new(),
            isbn: None,
            editors: Vec::new(),
            doi,
            arxiv_id: epmc_arxiv_id,
            arxiv_version: epmc_arxiv_ver,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: rec_url,
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Index,
            evidence_ids: vec![ev_id],
        });
        evs.push(ev);
    }

    Ok((cands, evs))
}
