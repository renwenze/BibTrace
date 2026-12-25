//! Round 2 Full-Coverage LLM Final Arbiter & Web-Search Fallback (`llm.rs`).
//!
//! Design Principles:
//! 1. **Rule-First Efficiency**: Entries that pass Round 1 deterministic rules (`PASS`) make **zero** LLM calls.
//! 2. **100% Non-Passing Coverage & Definitive Verdict**:
//!    - When candidates exist: `adjudicate_non_passing_entry_with_llm` inspects full BibTeX context + top 6
//!      retrieved database candidates (with aggregated `alt_years` & `alt_publishers`) for a definitive outcome.
//!    - When Round 1 found **0 candidates** (or all initial candidates were rejected as unrelated):
//!      `adjudicate_not_found_with_llm_search` invokes native server-side web search (DeepSeek `deepseek_web_search` /
//!      `deepseek_read_url`, Bailian `enable_search`, etc. with automatic graceful fallback) PLUS LLM query-rewrite
//!      re-retrieval against Crossref / OpenAlex / Open Library, accepting web hits ONLY when backed by a real
//!      verifiable HTTPS scholarly/library URL.
//! 3. **Production Resilience**: Bounded concurrency semaphore + exponential backoff retry on HTTP `429` / `5xx` / timeouts.

use crate::credentials::sanitize_url_or_query;
use crate::models::{
    CandidateVersion, ConflictState, CredentialState, EvaluationBucket, EvidenceRecord,
    ExistenceStatus, FieldSeverity, FieldStatus, FrozenSourceConfig, LinkState,
    ProviderAttemptLog, ProviderAttemptStatus, ResourceCategory, SourceRole,
};
use crate::normalize::{
    canonical_title_for_match, collapse_ws, normalize_doi_str, parse_bibtex_authors,
    strip_book_series_descriptors, title_numbers_compatible, title_similarity, NormalizedEntryData,
};
use crate::providers::{
    infer_venue_track, is_private_or_loopback_ip, sanitize_report_record_url, ProviderTestResult,
};
use crate::resolve::{resolve_entity_and_versions, ResolutionOutput};
use crate::retrieve::{EntryRetrievalBundle, RetrievalBackend};
use crate::storage::Storage;
use crate::verify::{verify_entry_fields, FieldVerificationSummary};
use anyhow::{anyhow, Result};
use chrono::Utc;
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;

/// Limits concurrent outbound LLM API calls across worker tasks to avoid burst HTTP 429 throttling.
static LLM_CONCURRENCY_SEMAPHORE: Lazy<Semaphore> = Lazy::new(|| Semaphore::new(4));

#[derive(Debug, Clone)]
pub struct ActiveLlmRuntimeConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

/// Validates user-configured OpenAI-compatible endpoint URL.
pub fn validate_llm_base_url(raw_base: &str) -> Result<String> {
    let trimmed = raw_base.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|e| anyhow!("Invalid LLM Base URL: {}", e))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("Missing host in LLM Base URL"))?
        .to_ascii_lowercase();

    let is_local_loopback = host == "localhost" || host == "127.0.0.1";
    if parsed.scheme() == "http" {
        if !is_local_loopback {
            return Err(anyhow!(
                "Remote LLM endpoints must use https:// (http:// is only permitted for localhost Ollama/LM Studio)"
            ));
        }
    } else if parsed.scheme() != "https" {
        return Err(anyhow!("Unsupported URL scheme '{}'", parsed.scheme()));
    }

    if !is_local_loopback {
        if host.ends_with(".local") || host.ends_with(".internal") {
            return Err(anyhow!("Internal hostname '{}' is blocked", host));
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            if is_private_or_loopback_ip(&ip) {
                return Err(anyhow!("Private/internal IP '{}' is blocked", ip));
            }
        }
    }

    Ok(trimmed.to_string())
}

/// Validates a URL returned by LLM web search: must be a public `https://` scholarly, library, archive,
/// university, government, or publisher URL (blocking private IPs, localhost, and generic social/code-paste noise).
fn validate_web_evidence_url(raw_url: &str) -> Option<String> {
    let clean = sanitize_report_record_url(raw_url.trim())?;
    let parsed = Url::parse(&clean).ok()?;
    if parsed.scheme() != "https" {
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
    // Reject obvious circular `.bib` paste / social media sites that often mirror hallucinated citations
    let noisy_hosts = [
        "pastebin.com",
        "gist.github.com",
        "reddit.com",
        "x.com",
        "twitter.com",
        "facebook.com",
        "zhihu.com",
        "csdn.net",
    ];
    if noisy_hosts
        .iter()
        .any(|nh| host == *nh || host.ends_with(&format!(".{}", nh)))
    {
        return None;
    }
    if clean.ends_with(".bib") {
        return None;
    }
    Some(clean)
}

pub async fn test_llm_endpoint(
    storage: &Storage,
    base_url_override: Option<&str>,
    model_override: Option<&str>,
    api_key_override: Option<&str>,
) -> ProviderTestResult {
    let now = Utc::now().to_rfc3339();
    let saved = match storage.get_llm_settings() {
        Ok(s) => s,
        Err(e) => {
            return ProviderTestResult {
                provider: "llm_assist".to_string(),
                state: CredentialState::ServiceError,
                message_zh: format!("读取配置失败：{}", e),
                message_en: format!("Failed to load settings: {}", e),
                tested_at: now,
            }
        }
    };

    let base_raw = base_url_override
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(saved.base_url.as_str());
    let model = model_override
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(saved.model.as_str());
    let key_opt: Option<String> = match api_key_override {
        Some(k) if !k.trim().is_empty() => Some(k.trim().to_string()),
        _ => storage.get_decrypted_secret("llm_assist").ok().flatten(),
    };

    let valid_base = match validate_llm_base_url(base_raw) {
        Ok(u) => u,
        Err(e) => {
            return ProviderTestResult {
                provider: "llm_assist".to_string(),
                state: CredentialState::ServiceError,
                message_zh: format!("接口地址校验未通过：{}", e),
                message_en: format!("Base URL validation failed: {}", e),
                tested_at: now,
            }
        }
    };

    let is_local = valid_base.starts_with("http://localhost:")
        || valid_base.starts_with("http://127.0.0.1:");
    if key_opt.is_none() && !is_local {
        return ProviderTestResult {
            provider: "llm_assist".to_string(),
            state: CredentialState::Unconfigured,
            message_zh: "远端大模型接口需先填写 API Key（本地 Ollama 可免填）。".to_string(),
            message_en: "Remote LLM endpoint requires an API Key (local Ollama does not).".to_string(),
            tested_at: now,
        };
    }

    let cfg = ActiveLlmRuntimeConfig {
        base_url: valid_base,
        model: model.to_string(),
        api_key: key_opt,
    };

    match call_openai_compatible_json(
        &cfg,
        "You are a citation checker health probe. Return JSON: {\"ok\":true}",
        "Ping",
        64,
        false,
    )
    .await
    {
        Ok(_) => {
            let msg_zh = format!("LLM 接口连接正常（模型 `{}` 响应通过）。", cfg.model);
            let msg_en = format!("LLM endpoint verified (model `{}` responded).", cfg.model);
            let _ = storage.record_llm_test(CredentialState::Valid, &msg_zh);
            ProviderTestResult {
                provider: "llm_assist".to_string(),
                state: CredentialState::Valid,
                message_zh: msg_zh,
                message_en: msg_en,
                tested_at: now,
            }
        }
        Err((state, detail)) => {
            let _ = storage.record_llm_test(state, &detail);
            ProviderTestResult {
                provider: "llm_assist".to_string(),
                state,
                message_zh: format!("LLM 连接测试失败：{}", detail),
                message_en: format!("LLM connection test failed: {}", detail),
                tested_at: now,
            }
        }
    }
}

pub fn load_active_llm_config(storage: &Storage) -> Option<ActiveLlmRuntimeConfig> {
    let settings = storage.get_llm_settings().ok()?;
    if !settings.available {
        return None;
    }
    let valid_base = validate_llm_base_url(&settings.base_url).ok()?;
    let api_key = storage.get_decrypted_secret("llm_assist").ok().flatten();
    Some(ActiveLlmRuntimeConfig {
        base_url: valid_base,
        model: settings.model,
        api_key,
    })
}

fn attach_vendor_web_search_params(payload: &mut Value, base_url: &str) {
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("api.deepseek.com") {
        // DeepSeek official Chat Completions server-side web search & URL reader tools
        payload["tools"] = serde_json::json!([
            { "type": "deepseek_web_search", "name": "deepseek_web_search" },
            { "type": "deepseek_read_url", "name": "deepseek_read_url" }
        ]);
    } else if lower.contains("dashscope.aliyuncs.com") {
        payload["enable_search"] = serde_json::json!(true);
    } else if lower.contains("open.bigmodel.cn") {
        payload["tools"] = serde_json::json!([
            { "type": "web_search", "web_search": { "enable": true } }
        ]);
    }
}

async fn call_openai_compatible_json(
    cfg: &ActiveLlmRuntimeConfig,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
    enable_web_search: bool,
) -> std::result::Result<String, (CredentialState, String)> {
    let _permit = LLM_CONCURRENCY_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| (CredentialState::ServiceError, "Semaphore closed".to_string()))?;

    let endpoint = if cfg.base_url.ends_with("/chat/completions") {
        cfg.base_url.clone()
    } else {
        format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'))
    };

    let timeout_secs = if enable_web_search { 65 } else { 32 };
    let client = Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| (CredentialState::ServiceError, e.to_string()))?;

    let mut use_vendor_search = enable_web_search;
    let backoffs_ms = [0u64, 950, 2300];
    let mut last_err = (
        CredentialState::ServiceError,
        "LLM request failed".to_string(),
    );

    for (attempt_idx, &delay_ms) in backoffs_ms.iter().enumerate() {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }

        let mut payload = serde_json::json!({
            "model": cfg.model,
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        });
        if use_vendor_search {
            attach_vendor_web_search_params(&mut payload, &cfg.base_url);
        }

        let mut req = client.post(&endpoint).json(&payload);
        if let Some(k) = &cfg.api_key {
            if !k.trim().is_empty() {
                req = req.header("Authorization", format!("Bearer {}", k.trim()));
            }
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let st = if e.is_timeout() {
                    CredentialState::Timeout
                } else {
                    CredentialState::ServiceError
                };
                last_err = (st, sanitize_url_or_query(&e.to_string()));
                if attempt_idx + 1 < backoffs_ms.len() {
                    continue;
                }
                return Err(last_err);
            }
        };

        let status = resp.status();
        let code = status.as_u16();
        if code == 401 {
            return Err((
                CredentialState::AuthFailed,
                "HTTP 401 Unauthorized (Invalid LLM API Key)".to_string(),
            ));
        }
        if code == 403 {
            return Err((
                CredentialState::PermissionDenied,
                "HTTP 403 Forbidden".to_string(),
            ));
        }
        // If a specific sub-model rejects vendor `tools` (`deepseek_web_search` / `enable_search`) with 400/422,
        // immediately downgrade `use_vendor_search = false` and retry cleanly without failing!
        if use_vendor_search && (code == 400 || code == 422) {
            use_vendor_search = false;
            let mut plain_payload = serde_json::json!({
                "model": cfg.model,
                "temperature": 0.0,
                "max_tokens": max_tokens,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ]
            });
            let _ = &mut plain_payload;
            let mut fallback_req = client.post(&endpoint).json(&plain_payload);
            if let Some(k) = &cfg.api_key {
                if !k.trim().is_empty() {
                    fallback_req = fallback_req.header("Authorization", format!("Bearer {}", k.trim()));
                }
            }
            if let Ok(fb_resp) = fallback_req.send().await {
                if fb_resp.status().is_success() {
                    if let Ok(body) = fb_resp.json::<Value>().await {
                        let content = body
                            .pointer("/choices/0/message/content")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        return Ok(content);
                    }
                }
            }
        }
        if code == 429 || code >= 500 {
            let st = if code == 429 {
                CredentialState::RateLimited
            } else {
                CredentialState::ServiceError
            };
            last_err = (st, format!("HTTP {}", code));
            if attempt_idx + 1 < backoffs_ms.len() {
                continue;
            }
            return Err(last_err);
        }
        if !status.is_success() {
            return Err((CredentialState::ServiceError, format!("HTTP {}", code)));
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| (CredentialState::ServiceError, e.to_string()))?;
        let content = body
            .pointer("/choices/0/message/content")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        return Ok(content);
    }

    Err(last_err)
}

/// Strips `<think>...</think>` blocks and Markdown fences before extracting the first balanced JSON object.
fn extract_first_json_object(raw: &str) -> Option<Value> {
    static THINK_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?is)<think>.*?</think>").unwrap());
    let without_think = THINK_RE.replace_all(raw, "");
    let trimmed = without_think
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```JSON")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();

    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end > start {
        serde_json::from_str::<Value>(&trimmed[start..=end]).ok()
    } else {
        None
    }
}

async fn query_llm_or_mock(
    backend: &RetrievalBackend,
    llm_cfg: Option<&ActiveLlmRuntimeConfig>,
    primary_op: &str,
    primary_key: &str,
    fallback_ops: &[(&str, String)],
    sys_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
    enable_web_search: bool,
) -> Option<(String, u64)> {
    let started = Instant::now();
    match backend {
        RetrievalBackend::Mock { transport, .. } => {
            if transport.has_registered("llm_assist", primary_op, primary_key) {
                let out = transport.call("llm_assist", primary_op, primary_key);
                if out.status == ProviderAttemptStatus::Ok {
                    return out.error_detail.map(|json_reply| (json_reply, 2));
                }
            }
            for (op, k) in fallback_ops {
                if transport.has_registered("llm_assist", op, k) {
                    let fb = transport.call("llm_assist", op, k);
                    if fb.status == ProviderAttemptStatus::Ok {
                        return fb.error_detail.map(|json_reply| (json_reply, 2));
                    }
                }
            }
            None
        }
        RetrievalBackend::Live { .. } => {
            let cfg = llm_cfg?;
            let reply = call_openai_compatible_json(
                cfg,
                sys_prompt,
                user_prompt,
                max_tokens,
                enable_web_search,
            )
            .await
            .ok()?;
            Some((reply, started.elapsed().as_millis() as u64))
        }
    }
}

fn has_explicit_decimal_or_v_version_conflict(a: &str, b: &str) -> bool {
    static EXPLICIT_VER_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)\b(v\d+(?:\.\d+)*|\d+\.\d+)\b").unwrap());
    let va: Vec<String> = EXPLICIT_VER_RE
        .find_iter(a)
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect();
    let vb: Vec<String> = EXPLICIT_VER_RE
        .find_iter(b)
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect();
    !va.is_empty() && !vb.is_empty() && va != vb && !title_numbers_compatible(a, b)
}

/// Unified Round-2 Full-Context LLM Final Arbiter over retrieved database candidates.
#[allow(clippy::too_many_arguments)]
pub async fn adjudicate_non_passing_entry_with_llm(
    entry_id: &str,
    raw_entry_type: &str,
    raw_fields: &BTreeMap<String, String>,
    norm: &NormalizedEntryData,
    res: &mut ResolutionOutput,
    field_summary: &mut FieldVerificationSummary,
    recovered_title_from_id: bool,
    required_fields: Option<&[String]>,
    round1_bucket: EvaluationBucket,
    attempts: &mut Vec<ProviderAttemptLog>,
    backend: &RetrievalBackend,
    llm_cfg: Option<&ActiveLlmRuntimeConfig>,
) -> bool {
    if round1_bucket == EvaluationBucket::Pass || res.versions.is_empty() {
        return false;
    }
    if norm.resource_category == ResourceCategory::Book
        && res.versions.iter().take(6).all(|v| v.version_type == "BOOK_REVIEW")
    {
        return false;
    }

    let cands_json: Vec<Value> = res
        .versions
        .iter()
        .take(6)
        .map(|c| {
            serde_json::json!({
                "version_id": c.version_id,
                "version_type": c.version_type,
                "title": c.title,
                "authors": c.authors.iter().map(|a| &a.raw).collect::<Vec<_>>(),
                "editors": c.editors.iter().map(|a| &a.raw).collect::<Vec<_>>(),
                "year": c.year,
                "alt_years": c.alt_years,
                "venue": c.venue,
                "track": c.track,
                "publisher": c.publisher,
                "alt_publishers": c.alt_publishers,
                "volume": c.volume,
                "number": c.number,
                "pages": c.pages,
                "doi": c.doi,
                "isbn": c.isbn,
                "arxiv_id": c.arxiv_id,
            })
        })
        .collect();

    let r1_flagged_fields: Vec<Value> = field_summary
        .fields
        .iter()
        .filter(|f| {
            matches!(
                f.status,
                FieldStatus::Incorrect | FieldStatus::Disputed | FieldStatus::Unknown
            )
        })
        .map(|f| {
            serde_json::json!({
                "field": f.field,
                "input_value": f.raw,
                "candidate_reference_value": f.reference_value,
                "round1_status": f.status,
                "round1_reason": f.reason,
            })
        })
        .collect();

    let input_payload = serde_json::json!({
        "bibtex_entry_type": raw_entry_type,
        "resource_category": norm.resource_category,
        "user_required_fields": required_fields,
        "raw_fields": raw_fields,
        "round1_status": {
            "existence": res.existence,
            "tentative_cited_version_id": res.cited_version_id,
            "flagged_fields": r1_flagged_fields,
        },
        "retrieved_candidates": cands_json,
    });

    let sys = r#"You are an authoritative academic bibliography final arbiter. Round-1 deterministic string rules could not pass this BibTeX entry. Using ONLY the provided `retrieved_candidates` from scholarly databases, make a DEFINITIVE judgment:

1. WORK IDENTITY (`decision`):
   - `"MATCHED"`: At least one candidate in `retrieved_candidates` is the SAME scholarly work (pick the exact `version_id` best matching the user's cited edition/version; if citing a preprint and a formal published version is also in `retrieved_candidates`, put the formal one in `formal_version_id`).
     IMPORTANT scholarly domain rules for `"MATCHED"`:
     * Foreign-language classics cited by their standard English translated title (e.g. Einstein 1906 Ann. Phys. Vol. 19 pp. 371-381 "On the theory of the Brownian movement" == "Zur Theorie der Brownschen Bewegung") ARE the same work when author, year, journal, and volume/pages match!
     * Books (`@book`, `@inbook`, `@incollection`, `@phdthesis`) have many editions/reprints across decades or centuries: a historical original edition (e.g. 1687, 1833, 1947) matched to a modern digitized e-book or public-domain POD reprint (CreateSpace, Creative Media Partners, Dover, Princeton Legacy 2016-2018) IS the same work!
     * Book chapters (`@incollection` / `@inbook`): if only the parent whole-book (`BOOK_FORMAL`) is in `retrieved_candidates` (where candidate `title` equals input `booktitle`), it IS a valid match confirming the parent monograph!
     * Cross-script author transliterations (`Liapounoff` == `Lyapunov`), diacritics, concatenated initials (`JA` == `J. A.`), historical German `"Von M. Planck"` OCR'd as `Planck, VM`, or corporate/team authorship (`OpenAI` / `DeepMind` / `WHO` vs listed team members on the same report) ARE valid matches!
     * NEVER match a `@book` to a journal `BOOK_REVIEW`, and NEVER merge genuinely different papers by different authors or different model versions (`v1` vs `v2`, `2.1` vs `2.2`).
   - `"NOT_FOUND"`: NONE of the `retrieved_candidates` is the cited work.

2. FIELD ADJUDICATION (`field_reviews` — required when `decision == "MATCHED"`):
   Evaluate EVERY non-matching user field (`title`, `author`, `editor`, `year`, `journal`, `booktitle`, `volume`, `number`, `pages`, `publisher`, `edition`, `eprint`, `url`):
   - `"EQUIVALENT"`: Benign scholarly/edition variation — DO NOT penalize the author! Includes:
     * Book first-edition / historical / legitimate reprint `year` vs modern digitized/POD reprint year; or journal online-first vs print `year` (±1-2 yrs);
     * Historical original printer (`PD Hardy`), original university press (`Univ of California Press` vs `Dover` reprint), parent/merged publisher group (`Springer` vs `Springer-Verlag` / `NPG`), corporate suffixes (`Elsevier BV`), or standard abbreviations (`Univ.`, `APS`);
     * `@incollection` `booktitle` matching parent book's `title`, and chapter `title`/`pages` when matched to a whole-book record;
     * Translated title of a verified non-English paper, subtitle omission, or publisher series/volume suffix (`(AM-17)` vs `(AM-17), Volume 17`);
     * Author transliteration, initials, diacritics, or corporate team name; ISO-4 journal abbreviations (`Ann. Phys.`, `Phys. Rev. E`) or `arXiv preprint arXiv:...`; start-page-only (`133` vs `133-138`), elided pages (`63--95`), or electronic article IDs (`e1002442`); combined issues (`1` vs `1-2`); publisher PDF URLs in `eprint` or `url`.
   - `"ERROR"`: Genuine factual error in the user's `.bib` (wrong year on a modern article, wrong journal/venue, Workshop/Findings falsely cited as Main conference, missing/wrong/swapped co-authors, wrong volume/pages, or wrong DOI).

Reply ONLY in strict JSON (put `decision` and `matched_version_id` FIRST):
{"decision":"MATCHED"|"NOT_FOUND","matched_version_id":"<exact version_id or null>","formal_version_id":"<exact version_id or null>","field_reviews":[{"field":"<field>","verdict":"EQUIVALENT"|"ERROR","reason_zh":"<简明中文依据>"}],"summary_zh":"<一句话中文总结>"}"#;

    let usr = serde_json::to_string(&input_payload).unwrap_or_default();

    let q_title_key = norm
        .normalized_fields
        .get("title")
        .cloned()
        .unwrap_or_else(|| entry_id.to_string());
    let mut fallback_mock_keys: Vec<(&str, String)> = Vec::new();
    if let Some(cid) = &res.cited_version_id {
        fallback_mock_keys.push(("field_equivalence", cid.clone()));
    }
    if let Some(first_v) = res.versions.first() {
        fallback_mock_keys.push(("field_equivalence", first_v.version_id.clone()));
    }
    fallback_mock_keys.push(("disambiguate", q_title_key.clone()));

    let Some((reply, elapsed_ms)) = query_llm_or_mock(
        backend,
        llm_cfg,
        "adjudicate_entry",
        &q_title_key,
        &fallback_mock_keys,
        sys,
        &usr,
        900,
        false,
    )
    .await
    else {
        return false;
    };

    attempts.push(ProviderAttemptLog {
        attempt_id: Uuid::new_v4().to_string(),
        entry_id: Some(entry_id.to_string()),
        stage: "R2_LLM_ARBITER".to_string(),
        round: 2,
        provider: "llm_assist".to_string(),
        operation: "adjudicate_entry".to_string(),
        sanitized_query: q_title_key,
        status: ProviderAttemptStatus::Ok,
        http_status: Some(200),
        candidates_count: res.versions.len().min(6),
        from_cache: false,
        elapsed_ms,
        error_detail: None,
        attempted_at: Utc::now().to_rfc3339(),
    });

    let Some(parsed) = extract_first_json_object(&reply) else {
        return false;
    };

    if let Some(legacy_results) = parsed.get("results").and_then(|r| r.as_array()) {
        return apply_field_judgments_only(legacy_results, field_summary);
    }

    let decision_str = parsed
        .get("decision")
        .and_then(|d| d.as_str())
        .map(|s| s.to_ascii_uppercase())
        .or_else(|| {
            parsed.get("same_work").and_then(|b| b.as_bool()).map(|sw| {
                if sw {
                    "MATCHED".to_string()
                } else {
                    "NOT_FOUND".to_string()
                }
            })
        })
        .unwrap_or_default();

    let summary_zh = parsed
        .get("summary_zh")
        .or_else(|| parsed.get("reason"))
        .and_then(|s| s.as_str())
        .unwrap_or("经第 2 轮 LLM 结合权威检索证据完成终审裁定");

    if decision_str == "NOT_FOUND" || decision_str == "NO_CANDIDATE_MATCHES" {
        res.existence = ExistenceStatus::NotFound;
        res.cited_version_id = None;
        res.formal_version_id = None;
        res.latest_version_id = None;
        res.preferred_version_id = None;
        res.must_disambiguate = false;
        res.reason_codes
            .push("LLM_ROUND2_CONFIRMED_NOT_FOUND".to_string());
        for c in &mut res.pre_conflicts {
            if c.state == ConflictState::Open && c.conflict_type == "CANDIDATE_AMBIGUITY" {
                c.state = ConflictState::AutoResolved;
                c.reason = format!("[LLM 终审裁定] {}", summary_zh);
            }
        }
        *field_summary = verify_entry_fields(
            raw_fields,
            norm,
            None,
            None,
            &BTreeMap::new(),
            recovered_title_from_id,
            required_fields,
        );
        return true;
    }

    if decision_str != "MATCHED" {
        return false;
    }

    let chosen_vid = parsed
        .get("matched_version_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| res.cited_version_id.clone());

    let Some(chosen_vid) = chosen_vid else {
        return false;
    };

    let Some(mut chosen_cand) = res
        .versions
        .iter()
        .find(|v| v.version_id == chosen_vid && v.version_type != "BOOK_REVIEW")
        .cloned()
    else {
        return false;
    };

    if let Some(ut) = norm.normalized_fields.get("title") {
        if has_explicit_decimal_or_v_version_conflict(ut, &chosen_cand.title) {
            return false;
        }
    }

    let user_y = norm
        .normalized_fields
        .get("year")
        .and_then(|y| y.parse::<i32>().ok());
    let core_chosen_t = strip_book_series_descriptors(&chosen_cand.title);
    let mut best_vid = chosen_cand.version_id.clone();

    for v in &res.versions {
        if v.version_type == "BOOK_REVIEW" {
            continue;
        }
        let same_sibling = v.version_id == chosen_cand.version_id
            || (v.version_type == "BOOK_FORMAL"
                && chosen_cand.version_type == "BOOK_FORMAL"
                && title_similarity(&core_chosen_t, &strip_book_series_descriptors(&v.title))
                    >= 0.90);
        if same_sibling {
            if let Some(vy) = v.year {
                if !chosen_cand.alt_years.contains(&vy) {
                    chosen_cand.alt_years.push(vy);
                }
                if user_y == Some(vy) {
                    best_vid = v.version_id.clone();
                }
            }
            for &ay in &v.alt_years {
                if !chosen_cand.alt_years.contains(&ay) {
                    chosen_cand.alt_years.push(ay);
                }
            }
            if let Some(vp) = &v.publisher {
                if !chosen_cand
                    .alt_publishers
                    .iter()
                    .any(|ep| ep.eq_ignore_ascii_case(vp))
                {
                    chosen_cand.alt_publishers.push(vp.clone());
                }
            }
            for ap in &v.alt_publishers {
                if !chosen_cand
                    .alt_publishers
                    .iter()
                    .any(|ep| ep.eq_ignore_ascii_case(ap))
                {
                    chosen_cand.alt_publishers.push(ap.clone());
                }
            }
        }
    }
    chosen_cand.alt_years.sort_unstable();

    let work_id = format!("work:{}", entry_id);
    for v in &mut res.versions {
        if v.version_id == best_vid || v.version_id == chosen_cand.version_id {
            v.work_id = Some(work_id.clone());
            v.alt_years = chosen_cand.alt_years.clone();
            v.alt_publishers = chosen_cand.alt_publishers.clone();
        }
    }

    let final_cited = res
        .versions
        .iter()
        .find(|v| v.version_id == best_vid)
        .cloned()
        .unwrap_or(chosen_cand);

    let formal_override_vid = parsed
        .get("formal_version_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .and_then(|fvid| {
            res.versions
                .iter()
                .find(|v| v.version_id == fvid && v.version_type != "PREPRINT")
                .map(|v| v.version_id.clone())
        });

    let formal_vid = if final_cited.version_type != "PREPRINT" {
        Some(final_cited.version_id.clone())
    } else {
        formal_override_vid.or_else(|| res.formal_version_id.clone())
    };
    let pref_vid = formal_vid
        .clone()
        .unwrap_or_else(|| final_cited.version_id.clone());

    let has_open_id_mismatch = res
        .pre_conflicts
        .iter()
        .any(|c| c.state == ConflictState::Open && c.conflict_type == "IDENTIFIER_MISMATCH");

    res.existence = ExistenceStatus::Confirmed;
    res.cited_version_id = Some(final_cited.version_id.clone());
    res.formal_version_id = formal_vid;
    res.latest_version_id = Some(pref_vid.clone());
    res.preferred_version_id = Some(pref_vid.clone());
    res.must_disambiguate = false;
    res.reason_codes
        .push("LLM_ROUND2_ADJUDICATED".to_string());

    for c in &mut res.pre_conflicts {
        if c.state == ConflictState::Open
            && matches!(
                c.conflict_type.as_str(),
                "CANDIDATE_AMBIGUITY" | "SOURCE_DISAGREEMENT"
            )
        {
            c.state = ConflictState::AutoResolved;
            c.selected_value = Some(final_cited.version_id.clone());
            c.reason = format!("[LLM 终审裁定] {}", summary_zh);
        }
    }

    let pref_cand = res
        .versions
        .iter()
        .find(|v| v.version_id == pref_vid)
        .unwrap_or(&final_cited);

    *field_summary = verify_entry_fields(
        raw_fields,
        norm,
        Some(&final_cited),
        Some(pref_cand),
        &BTreeMap::new(),
        recovered_title_from_id,
        required_fields,
    );

    if let Some(reviews) = parsed.get("field_reviews").and_then(|r| r.as_array()) {
        apply_unified_field_reviews(reviews, norm, &final_cited, field_summary, has_open_id_mismatch);
    }

    true
}

/// Round 2 Live Web Search & Query-Rewrite Fallback for entries that ended Round 1 / candidate check
/// as `NOT_FOUND` (e.g. `0` database hits due to rare monographs, technical reports, theses, non-English titles, or typos).
///
/// 1. Invokes the LLM with native server-side web search enabled (`deepseek_web_search` + `deepseek_read_url` on DeepSeek,
///    `enable_search` on Bailian, etc., gracefully falling back if unsupported by the selected sub-model).
/// 2. If the LLM proposes `rewritten_queries`, runs a second-pass live lookup against enabled authoritative databases
///    (Crossref / OpenAlex / Open Library) first!
/// 3. If database re-retrieval still yields 0 hits, accepts a direct LLM web-search discovery **ONLY** when accompanied
///    by a valid, public, non-noisy `https://` scholarly/library/publisher URL (`verified_url`), recording full URL provenance!
#[allow(clippy::too_many_arguments)]
pub async fn adjudicate_not_found_with_llm_search(
    entry_id: &str,
    raw_entry_type: &str,
    raw_fields: &BTreeMap<String, String>,
    norm: &NormalizedEntryData,
    frozen: &FrozenSourceConfig,
    bundle: &mut EntryRetrievalBundle,
    res: &mut ResolutionOutput,
    field_summary: &mut FieldVerificationSummary,
    backend: &RetrievalBackend,
    llm_cfg: Option<&ActiveLlmRuntimeConfig>,
) -> bool {
    if res.existence != ExistenceStatus::NotFound {
        return false;
    }

    let q_title_key = norm
        .normalized_fields
        .get("title")
        .cloned()
        .unwrap_or_else(|| entry_id.to_string());

    let input_payload = serde_json::json!({
        "bibtex_entry_type": raw_entry_type,
        "resource_category": norm.resource_category,
        "raw_fields": raw_fields,
    });

    let sys = r#"You are a strict academic bibliography investigator equipped with web search. Standard database queries returned NO match for this BibTeX entry.
1. Search the web (prioritizing DOI.org, publisher pages, Google Books, WorldCat/libraries, university repositories `.edu`/`.ac.*`, Archive.org, arXiv, PubMed) to verify whether this exact scholarly work genuinely exists.
2. Also provide 1-2 `rewritten_queries` (fixing OCR/spelling typos, stripping noisy tags, or restoring the original-language title of a translated classic) for scholarly catalog lookup.
3. ANTI-HALLUCINATION RULE: You MUST set `"found_online": true` ONLY if you found an actual, real, authoritative `https://` web page confirming this work (`verified_url` MUST be a real publisher/DOI/library/repository URL — NEVER guess or fabricate a URL, and NEVER trust a raw `.bib` paste). If the work cannot be verified online, set `"found_online": false`.

Reply ONLY in strict JSON:
{"found_online":true|false,"verified_url":"<real https:// URL or null>","verified_doi":"<10.xxxx/... or null>","official_title":"<title>","official_authors":"<Last, First and ...>","official_year":2020,"official_venue":"<journal/booktitle or null>","official_publisher":"<publisher or null>","official_volume":"<vol or null>","official_number":"<issue or null>","official_pages":"<pages or null>","rewritten_queries":["<corrected/native title query>"],"field_reviews":[{"field":"<field>","verdict":"EQUIVALENT"|"ERROR","reason_zh":"<简明中文依据>"}],"summary_zh":"<一句话中文核查说明>"}"#;

    let usr = serde_json::to_string(&input_payload).unwrap_or_default();

    let Some((reply, elapsed_ms)) = query_llm_or_mock(
        backend,
        llm_cfg,
        "web_search_verify",
        &q_title_key,
        &[],
        sys,
        &usr,
        950,
        true,
    )
    .await
    else {
        return false;
    };

    bundle.attempts.push(ProviderAttemptLog {
        attempt_id: Uuid::new_v4().to_string(),
        entry_id: Some(entry_id.to_string()),
        stage: "R2_LLM_WEB_SEARCH".to_string(),
        round: 2,
        provider: "llm_assist".to_string(),
        operation: "web_search_verify".to_string(),
        sanitized_query: q_title_key.clone(),
        status: ProviderAttemptStatus::Ok,
        http_status: Some(200),
        candidates_count: 1,
        from_cache: false,
        elapsed_ms,
        error_detail: None,
        attempted_at: Utc::now().to_rfc3339(),
    });

    let Some(parsed) = extract_first_json_object(&reply) else {
        return false;
    };

    // Step A: Execute second-pass authoritative database lookup using `rewritten_queries` (or `verified_doi`) first!
    let mut new_db_cands = 0usize;
    if let Some(vdoi) = parsed
        .get("verified_doi")
        .and_then(|s| s.as_str())
        .and_then(normalize_doi_str)
    {
        if frozen.effective_sources.iter().any(|s| s == "crossref") {
            if let Some(out) = run_single_rewritten_db_lookup(
                backend,
                "crossref",
                true,
                entry_id,
                &vdoi,
                frozen.use_historical_cache,
            )
            .await
            {
                new_db_cands += out.candidates.len();
                bundle.candidates.extend(out.candidates);
                bundle.evidence.extend(out.evidence);
            }
        }
    }

    if new_db_cands == 0 {
        if let Some(rq_arr) = parsed.get("rewritten_queries").and_then(|a| a.as_array()) {
            for rq in rq_arr.iter().filter_map(|x| x.as_str()).take(2) {
                let rq_trim = rq.trim();
                if rq_trim.len() < 4
                    || canonical_title_for_match(rq_trim) == canonical_title_for_match(&q_title_key)
                {
                    continue;
                }
                let target_prov = if norm.resource_category == ResourceCategory::Book
                    && frozen.effective_sources.iter().any(|s| s == "open_library")
                {
                    Some("open_library")
                } else if frozen.effective_sources.iter().any(|s| s == "crossref") {
                    Some("crossref")
                } else if frozen.effective_sources.iter().any(|s| s == "openalex") {
                    Some("openalex")
                } else {
                    None
                };
                if let Some(prov) = target_prov {
                    if let Some(out) = run_single_rewritten_db_lookup(
                        backend,
                        prov,
                        false,
                        entry_id,
                        rq_trim,
                        frozen.use_historical_cache,
                    )
                    .await
                    {
                        new_db_cands += out.candidates.len();
                        bundle.candidates.extend(out.candidates);
                        bundle.evidence.extend(out.evidence);
                    }
                }
            }
        }
    }

    if new_db_cands > 0 {
        *res = resolve_entity_and_versions(entry_id, norm, bundle);
        let cited_v = res
            .cited_version_id
            .as_ref()
            .and_then(|cid| res.versions.iter().find(|v| &v.version_id == cid));
        let pref_v = res
            .preferred_version_id
            .as_ref()
            .and_then(|pid| res.versions.iter().find(|v| &v.version_id == pid));
        *field_summary = verify_entry_fields(
            raw_fields,
            norm,
            cited_v,
            pref_v,
            &res.disputed_source_fields,
            bundle.recovered_title_from_id.is_some(),
            frozen.required_fields.as_deref(),
        );
        if res.existence != ExistenceStatus::Confirmed || !field_summary.incorrect_fields.is_empty() {
            let _ = adjudicate_non_passing_entry_with_llm(
                entry_id,
                raw_entry_type,
                raw_fields,
                norm,
                res,
                field_summary,
                bundle.recovered_title_from_id.is_some(),
                frozen.required_fields.as_deref(),
                EvaluationBucket::Ambiguous,
                &mut bundle.attempts,
                backend,
                llm_cfg,
            )
            .await;
        }
        return true;
    }

    // Step B: Direct Web-Search Evidence Hit (strictly gated on a real validated `https://` scholarly/library URL!)
    let found_online = parsed
        .get("found_online")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let valid_url_opt = parsed
        .get("verified_url")
        .and_then(|s| s.as_str())
        .and_then(validate_web_evidence_url);

    let (true, Some(verified_url)) = (found_online, valid_url_opt) else {
        res.reason_codes
            .push("LLM_WEB_SEARCH_CONFIRMED_NOT_FOUND".to_string());
        return true;
    };

    let off_title = parsed
        .get("official_title")
        .and_then(|s| s.as_str())
        .map(collapse_ws)
        .filter(|s| !s.is_empty())
        .or_else(|| norm.normalized_fields.get("title").cloned())
        .unwrap_or_default();
    if off_title.is_empty() {
        return false;
    }

    let off_doi = parsed
        .get("verified_doi")
        .and_then(|s| s.as_str())
        .and_then(normalize_doi_str);
    let off_authors_str = parsed
        .get("official_authors")
        .and_then(|s| s.as_str())
        .unwrap_or("");
    let off_authors = parse_bibtex_authors(off_authors_str);
    let off_year = parsed
        .get("official_year")
        .and_then(|y| y.as_i64().map(|n| n as i32).or_else(|| y.as_str()?.parse::<i32>().ok()));
    let off_venue = parsed
        .get("official_venue")
        .and_then(|s| s.as_str())
        .map(collapse_ws)
        .filter(|s| !s.is_empty());
    let off_pub = parsed
        .get("official_publisher")
        .and_then(|s| s.as_str())
        .map(collapse_ws)
        .filter(|s| !s.is_empty());
    let off_vol = parsed
        .get("official_volume")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let off_num = parsed
        .get("official_number")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let off_pages = parsed
        .get("official_pages")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut obs = BTreeMap::new();
    obs.insert("title".to_string(), off_title.clone());
    if !off_authors_str.is_empty() {
        obs.insert("author".to_string(), off_authors_str.to_string());
    }
    if let Some(y) = off_year {
        obs.insert("year".to_string(), y.to_string());
    }
    if let Some(v) = &off_venue {
        obs.insert("venue".to_string(), v.clone());
    }
    if let Some(p) = &off_pub {
        obs.insert("publisher".to_string(), p.clone());
    }
    obs.insert("verified_url".to_string(), verified_url.clone());

    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_string(&obs).unwrap_or_default().as_bytes());
    let snap_hash = hex::encode(&hasher.finalize()[..8]);

    let ev_id = format!("ev:{}:web:1", entry_id);
    let ev = EvidenceRecord {
        evidence_id: ev_id.clone(),
        provider: "llm_web_search".to_string(),
        source_role: SourceRole::Index,
        record_id: off_doi.clone().unwrap_or_else(|| "web_verified".to_string()),
        record_url: Some(verified_url.clone()),
        url_label: "WEB_EVIDENCE".to_string(),
        retrieved_at: Utc::now().to_rfc3339(),
        link_state: LinkState::Read,
        observed_fields: obs,
        origin_upstream: Some("llm_web_search".to_string()),
        snapshot_hash: snap_hash,
        from_cache: false,
    };

    let vtype = match norm.resource_category {
        ResourceCategory::Book => "BOOK_FORMAL",
        ResourceCategory::BookChapter => "BOOK_CHAPTER_FORMAL",
        ResourceCategory::JournalPaper => "JOURNAL_FORMAL",
        ResourceCategory::Preprint => "PREPRINT",
        _ => "CONFERENCE_FORMAL",
    };
    let vid = off_doi
        .as_ref()
        .map(|d| format!("doi:{}", d))
        .unwrap_or_else(|| format!("web:{}", &ev.snapshot_hash));

    let cand = CandidateVersion {
        version_id: vid.clone(),
        work_id: Some(format!("work:{}", entry_id)),
        version_type: vtype.to_string(),
        label: format!(
            "{} {}",
            off_venue
                .clone()
                .or_else(|| off_pub.clone())
                .unwrap_or_else(|| "Web Verified".to_string()),
            off_year.map(|y| y.to_string()).unwrap_or_default()
        )
        .trim()
        .to_string(),
        normalized_title: canonical_title_for_match(&off_title),
        title: off_title,
        authors: off_authors,
        year: off_year,
        alt_years: off_year.into_iter().collect(),
        date_type: Some("print".to_string()),
        date_raw: off_year.map(|y| y.to_string()),
        date_precision: "year".to_string(),
        venue: if norm.resource_category == ResourceCategory::Book {
            None
        } else {
            off_venue
        },
        track: None,
        volume: off_vol,
        number: off_num,
        pages: off_pages,
        article_number: None,
        publisher: off_pub.clone(),
        alt_publishers: off_pub.into_iter().collect(),
        isbn: None,
        editors: Vec::new(),
        doi: off_doi,
        arxiv_id: None,
        arxiv_version: None,
        acl_id: None,
        dblp_key: None,
        openreview_id: None,
        journal_ref: None,
        canonical_url: Some(verified_url),
        score: 0.95,
        match_track: "LLM_WEB_SEARCH".to_string(),
        source_role: SourceRole::Index,
        evidence_ids: vec![ev_id],
    };

    bundle.evidence.push(ev);
    bundle.candidates.push(cand.clone());
    res.versions.push(cand.clone());
    res.existence = ExistenceStatus::Confirmed;
    res.cited_version_id = Some(vid.clone());
    res.formal_version_id = if vtype != "PREPRINT" {
        Some(vid.clone())
    } else {
        None
    };
    res.latest_version_id = Some(vid.clone());
    res.preferred_version_id = Some(vid);
    res.must_disambiguate = false;
    res.reason_codes
        .push("LLM_ROUND2_WEB_SEARCH_VERIFIED".to_string());

    *field_summary = verify_entry_fields(
        raw_fields,
        norm,
        Some(&cand),
        Some(&cand),
        &BTreeMap::new(),
        bundle.recovered_title_from_id.is_some(),
        frozen.required_fields.as_deref(),
    );
    if let Some(reviews) = parsed.get("field_reviews").and_then(|r| r.as_array()) {
        apply_unified_field_reviews(reviews, norm, &cand, field_summary, false);
    }

    true
}

async fn run_single_rewritten_db_lookup(
    backend: &RetrievalBackend,
    provider: &str,
    is_doi: bool,
    entry_id: &str,
    query: &str,
    use_cache: bool,
) -> Option<crate::providers::ProviderCallOutcome> {
    let out = match backend {
        RetrievalBackend::Live { online, .. } => match (provider, is_doi) {
            ("crossref", true) => online.crossref_lookup_doi(entry_id, query, use_cache).await,
            ("crossref", false) => {
                online
                    .crossref_search_title(entry_id, query, "TITLE_PATH", use_cache)
                    .await
            }
            ("open_library", _) => {
                online
                    .open_library_search_book(entry_id, query, None, "TITLE_PATH", use_cache)
                    .await
            }
            ("openalex", _) => {
                online
                    .openalex_search(entry_id, query, false, "TITLE_PATH", use_cache)
                    .await
            }
            _ => return None,
        },
        RetrievalBackend::Mock { transport, .. } => {
            let op = if is_doi { "lookup_id" } else { "search_title" };
            if !transport.has_registered(provider, op, query) {
                return None;
            }
            transport.call(provider, op, query)
        }
    };
    if out.status == ProviderAttemptStatus::Ok && !out.candidates.is_empty() {
        Some(out)
    } else {
        None
    }
}

fn apply_unified_field_reviews(
    reviews: &[Value],
    norm: &NormalizedEntryData,
    cited_cv: &CandidateVersion,
    summary: &mut FieldVerificationSummary,
    has_open_id_mismatch: bool,
) {
    let eligible_fields = [
        "title",
        "author",
        "editor",
        "year",
        "journal",
        "booktitle",
        "volume",
        "number",
        "pages",
        "publisher",
        "edition",
        "eprint",
        "url",
    ];

    for item in reviews {
        let Some(fname) = item.get("field").and_then(|s| s.as_str()) else {
            continue;
        };
        if !eligible_fields.contains(&fname) {
            continue;
        }
        if fname == "doi" && has_open_id_mismatch {
            continue;
        }
        if matches!(fname, "booktitle" | "journal") {
            if let Some(in_v) = norm.normalized_fields.get(fname) {
                let in_tr = infer_venue_track(in_v, None, None);
                let ref_tr = cited_cv.track.clone().or_else(|| {
                    cited_cv.venue.as_deref().and_then(|rv| {
                        infer_venue_track(rv, cited_cv.doi.as_deref(), cited_cv.acl_id.as_deref())
                    })
                });
                if let (Some(it), Some(rt)) = (in_tr, ref_tr) {
                    if it != rt {
                        continue;
                    }
                }
            }
        }

        let verdict_str = item
            .get("verdict")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_default();
        let reason_zh = item
            .get("reason_zh")
            .or_else(|| item.get("reason"))
            .and_then(|s| s.as_str())
            .unwrap_or("经第 2 轮 LLM 结合权威证据核实");

        for fc in &mut summary.fields {
            if fc.field != fname {
                continue;
            }
            if verdict_str == "EQUIVALENT"
                && matches!(
                    fc.status,
                    FieldStatus::Incorrect | FieldStatus::Disputed | FieldStatus::Unknown
                )
            {
                fc.status = FieldStatus::Equivalent;
                fc.severity = FieldSeverity::Info;
                fc.reason = format!("[LLM 辅助核验] {}", reason_zh);
                fc.suggestion = None;
            } else if (verdict_str == "ERROR" || verdict_str == "GENUINE_ERROR")
                && matches!(fc.status, FieldStatus::Incorrect | FieldStatus::Disputed)
            {
                fc.status = FieldStatus::Incorrect;
                fc.severity = FieldSeverity::Error;
                fc.reason = format!("[LLM 复核确认错误] {}", reason_zh);
            }
        }
    }

    recompute_summary_lists(summary);
}

fn apply_field_judgments_only(arr: &[Value], summary: &mut FieldVerificationSummary) -> bool {
    let mut any_changed = false;
    for item in arr {
        let Some(fname) = item.get("field").and_then(|s| s.as_str()) else {
            continue;
        };
        if fname == "doi" {
            continue;
        }
        let is_eq = item
            .get("equivalent")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        let reason = item
            .get("reason")
            .and_then(|s| s.as_str())
            .unwrap_or("表层写法/简称/音译与权威记录等价");

        for fc in &mut summary.fields {
            if fc.field == fname && fc.status == FieldStatus::Incorrect && is_eq {
                fc.status = FieldStatus::Equivalent;
                fc.severity = FieldSeverity::Info;
                fc.reason = format!("[LLM 辅助核验] {}", reason);
                fc.suggestion = None;
                any_changed = true;
            }
        }
    }
    if any_changed {
        recompute_summary_lists(summary);
    }
    any_changed
}

fn recompute_summary_lists(summary: &mut FieldVerificationSummary) {
    summary.incorrect_fields = summary
        .fields
        .iter()
        .filter(|f| f.status == FieldStatus::Incorrect)
        .map(|f| f.field.clone())
        .collect();
    summary.disputed_fields = summary
        .fields
        .iter()
        .filter(|f| f.status == FieldStatus::Disputed)
        .map(|f| f.field.clone())
        .collect();
    summary.unknown_fields = summary
        .fields
        .iter()
        .filter(|f| f.status == FieldStatus::Unknown)
        .map(|f| f.field.clone())
        .collect();
}
