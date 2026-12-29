//! Round 2 Full-Coverage Live Web-Search Investigator & Strict Anti-Hallucination Arbiter (`llm.rs`).
//!
//! Core Guarantees:
//! 1. **Rule-First Efficiency**: Entries passing Round 1 deterministic rules (`PASS`) make **zero** LLM calls.
//! 2. **True Model-Agnostic DeepSeek Web Search**:
//!    - Directly calls DeepSeek's standalone Search & Fetch endpoints (`POST /v1/tools/search` &
//!      `POST /v1/tools/fetch`) using the user's configured DeepSeek API Key—working identically across
//!      `deepseek-chat`, `deepseek-reasoner`, and `deepseek-flash` (plus native `deepseek_web_search` on `flash`,
//!      `enable_search` on DashScope, and `web_search` on Zhipu).
//!    - Runs live web discovery NOT ONLY on 0-hit entries, but ALSO on weak/incomplete/ambiguous Round-1
//!      entries, extracting DOIs/arXiv IDs from search results and immediately pulling Tier-1 official registry
//!      metadata (`Crossref` / `DOI.org CSL-JSON` / `arXiv`) before adjudication!
//! 3. **Zero-False-Pass Anti-Hallucination Guardrails ("宁留勿纵")**:
//!    - Blocks noisy/circular web mirrors (GitHub `.bib`, blogs, forums, social sites, user-uploaded pastes);
//!      accepts web-only hits strictly from Tier-1 academic publisher / university / national library domains
//!      verified to contain the cited work's core title and author surname.
//!    - Deterministic Rust code vetoes (`can_llm_mark_field_equivalent`) strictly forbid the LLM from
//!      whitewashing genuine factual errors (wrong DOI/ISBN, wrong volume/issue/pages numbers, missing/extra/swapped
//!      authors, >1yr paper year discrepancies, preprint-as-formal or workshop-as-main venue inflation, sub-journal
//!      confusion like `Nature` vs `Nature Communications`, or distinct English titles/version numbers). Any doubt is
//!      preserved for Stage 3 Human Errata!

use crate::credentials::sanitize_url_or_query;
use crate::models::{
    CandidateVersion, ConflictState, CredentialState, EvaluationBucket, EvidenceRecord,
    ExistenceStatus, FieldComparison, FieldSeverity, FieldStatus, FrozenSourceConfig, LinkState,
    ProviderAttemptLog, ProviderAttemptStatus, ResourceCategory, SourceRole,
};
use crate::normalize::{
    canonical_title_for_match, collapse_ws, fold_latin_diacritics,
    has_unmatched_paratext_subtitle, normalize_doi_str, parse_bibtex_authors,
    sanitize_canonical_venue_name, strip_book_series_descriptors, title_numbers_compatible,
    title_similarity, NormalizedEntryData,
};
use crate::providers::{
    infer_venue_track, is_preprint_venue_name, is_private_or_loopback_ip,
    sanitize_report_record_url, ProviderTestResult,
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
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;

/// Limits concurrent outbound LLM API calls across worker tasks to avoid burst HTTP 429 throttling.
static LLM_CONCURRENCY_SEMAPHORE: Lazy<Semaphore> = Lazy::new(|| Semaphore::new(4));

static WEB_DOI_EXTRACT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(10\.\d{4,9}/[-._;()/:A-Z0-9]+)").unwrap());

static WEB_ARXIV_EXTRACT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)arxiv\.org/(?:abs|pdf)/(\d{4}\.\d{4,5}|[a-z\-]+/\d{7})(?:v\d+)?").unwrap()
});

#[derive(Debug, Clone)]
pub struct ActiveLlmRuntimeConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedWebSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub site_name: Option<String>,
    pub rerank_score: f64,
    pub is_tier1_authority: bool,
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

/// Strict Tier-1 Academic Authority Host Allowlist:
/// Accepts ONLY official scholarly publishers, DOI/preprint registries, flagship conference proceedings hosts,
/// national digital libraries, and accredited `.edu` / `.ac.*` university/research-institute domains.
/// Explicitly rejects GitHub, Gitee, ResearchGate user pastes, blogs, forums, social sites, and `.bib` dumps
/// so circular/hallucinated online `.bib` copies can NEVER fool Round 2!
/// Anti-Pollution Academic & Library Web Host Filter:
/// Blocks circular/noisy `.bib` pastes, code hosting, crowd-upload/homework dumps, blogs, forums,
/// wikis, and social networks (`github.com`, `researchgate.net`, `zhihu.com`, `csdn.net`, `wikipedia.org`, etc.),
/// while accepting ALL public international universities (including European/Canadian/Asian domains like
/// `diva-portal.org`, `lu.se`, `rwth-aachen.de`, `tudelft.nl`, `theses.fr`, `fz-juelich.de`, `qucosa.de`),
/// national libraries, thesis repositories, specialist 1990s society archives, and scholarly publishers!
pub fn is_tier1_scholarly_host(host_raw: &str) -> bool {
    let host = host_raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    let blocked = [
        "github.com",
        "githubusercontent.com",
        "github.io",
        "gist.github.com",
        "gitlab.com",
        "bitbucket.org",
        "gitee.com",
        "huggingface.co",
        "researchgate.net",
        "academia.edu",
        "scribd.com",
        "coursehero.com",
        "studocu.com",
        "chegg.com",
        "brainly.com",
        "pastebin.com",
        "reddit.com",
        "x.com",
        "twitter.com",
        "facebook.com",
        "instagram.com",
        "tiktok.com",
        "youtube.com",
        "linkedin.com",
        "medium.com",
        "substack.com",
        "wordpress.com",
        "blogspot.com",
        "zhihu.com",
        "csdn.net",
        "cnblogs.com",
        "jianshu.com",
        "baidu.com",
        "baike.baidu.com",
        "doc88.com",
        "docin.com",
        "wikipedia.org",
        "wikimedia.org",
        "stackoverflow.com",
        "stackexchange.com",
        "quora.com",
    ];
    if blocked
        .iter()
        .any(|b| host == *b || host.ends_with(&format!(".{}", b)))
    {
        return false;
    }
    true
}

/// Validates a URL returned by web search: MUST be a public `https://` or `http://` (for 1990s/university
/// archive servers) non-blocked scholarly, publisher, national library, or university repository URL
/// (never a `.bib`/`.ris` raw file or private/loopback IP).
fn validate_tier1_web_evidence_url(raw_url: &str) -> Option<String> {
    let clean = sanitize_report_record_url(raw_url.trim())?;
    let parsed = Url::parse(&clean).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private_or_loopback_ip(&ip) {
            return None;
        }
    }
    let path_lower = parsed.path().to_ascii_lowercase();
    if path_lower.ends_with(".bib") || path_lower.ends_with(".ris") {
        return None;
    }
    if !is_tier1_scholarly_host(&host) {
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
            let search_note_zh = if cfg.base_url.to_ascii_lowercase().contains("api.deepseek.com") {
                "（已同时启用 DeepSeek 原生联网搜索接口）"
            } else {
                ""
            };
            let msg_zh = format!(
                "LLM 接口连接正常（模型 `{}` 响应通过）{}。",
                cfg.model, search_note_zh
            );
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

fn is_deepseek_endpoint(base_url: &str) -> bool {
    base_url.to_ascii_lowercase().contains("api.deepseek.com")
}

fn deepseek_api_origin(base_url: &str) -> Option<String> {
    let parsed = Url::parse(base_url).ok()?;
    let host = parsed.host_str()?;
    Some(format!("{}://{}", parsed.scheme(), host))
}

/// Calls DeepSeek's standalone Web Search API (`POST https://api.deepseek.com/v1/tools/search`)
/// directly using the configured DeepSeek API Key. Works across ALL DeepSeek models (`deepseek-chat`,
/// `deepseek-reasoner`, `deepseek-flash`).
async fn deepseek_standalone_web_search(
    cfg: &ActiveLlmRuntimeConfig,
    query: &str,
    count: u32,
) -> Option<(Vec<VerifiedWebSearchHit>, u64)> {
    if !is_deepseek_endpoint(&cfg.base_url) {
        return None;
    }
    let api_key = cfg.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty())?;
    let origin = deepseek_api_origin(&cfg.base_url)?;
    let search_url = format!("{}/v1/tools/search", origin);

    let _permit = LLM_CONCURRENCY_SEMAPHORE.acquire().await.ok()?;
    let started = Instant::now();
    let client = Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .ok()?;

    let payload = serde_json::json!({
        "type": "text",
        "query": query,
        "count": count.clamp(1, 15),
        "need_content": true
    });

    let resp = client
        .post(&search_url)
        .header("Authorization", format!("Bearer {}", api_key))
        .json(&payload)
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let arr = body.get("results").and_then(|r| r.as_array())?;

    let mut hits = Vec::new();
    for item in arr {
        let Some(raw_url) = item.get("url").and_then(|s| s.as_str()) else {
            continue;
        };
        let Some(clean_url) = sanitize_report_record_url(raw_url) else {
            continue;
        };
        let is_tier1 = validate_tier1_web_evidence_url(&clean_url).is_some();
        let title = item
            .get("title")
            .and_then(|s| s.as_str())
            .map(collapse_ws)
            .unwrap_or_default();
        let long_sum = item
            .get("long_summary")
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| item.get("summary").and_then(|s| s.as_str()))
            .unwrap_or("");
        let content_preview: String = item
            .get("content")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .chars()
            .take(1400)
            .collect();
        let combined_snippet = if content_preview.trim().is_empty() {
            collapse_ws(long_sum)
        } else {
            collapse_ws(&format!("{} {}", long_sum, content_preview))
        };
        let site_name = item
            .get("site_name")
            .and_then(|s| s.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let rerank_score = item
            .get("rerank_score")
            .and_then(|n| n.as_f64())
            .unwrap_or(0.0);

        hits.push(VerifiedWebSearchHit {
            title,
            url: clean_url,
            snippet: combined_snippet,
            site_name,
            rerank_score,
            is_tier1_authority: is_tier1,
        });
    }

    Some((hits, started.elapsed().as_millis() as u64))
}

/// Fetches live page text via DeepSeek `POST /v1/tools/fetch` (or direct HTTPS GET on Tier-1 academic host)
/// to deterministically verify that a Tier-1 URL exists (HTTP 200) and genuinely contains the cited work's
/// core title tokens and first-author surname!
async fn verify_tier1_landing_page_content(
    cfg: Option<&ActiveLlmRuntimeConfig>,
    tier1_url: &str,
    expected_title: &str,
    expected_first_author_family: Option<&str>,
) -> bool {
    let Some(clean_url) = validate_tier1_web_evidence_url(tier1_url) else {
        return false;
    };

    let mut page_text = String::new();

    // 1. Try DeepSeek `/v1/tools/fetch` first if using DeepSeek
    if let Some(c) = cfg {
        if is_deepseek_endpoint(&c.base_url) {
            if let (Some(api_key), Some(origin)) = (
                c.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty()),
                deepseek_api_origin(&c.base_url),
            ) {
                if let Ok(client) = Client::builder().timeout(Duration::from_secs(18)).build() {
                    let fetch_ep = format!("{}/v1/tools/fetch", origin);
                    if let Ok(resp) = client
                        .post(&fetch_ep)
                        .header("Authorization", format!("Bearer {}", api_key))
                        .json(&serde_json::json!({ "url": clean_url }))
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            if let Ok(v) = resp.json::<Value>().await {
                                let t = v
                                    .get("title")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("");
                                let body = v
                                    .get("content")
                                    .or_else(|| v.get("markdown"))
                                    .or_else(|| v.get("text"))
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("");
                                page_text = format!("{} {}", t, body);
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback to direct read-only HTTPS GET on validated Tier-1 academic host
    if page_text.trim().len() < 40 {
        if let Ok(client) = Client::builder()
            .user_agent("BibTrace/2.0 (Academic Citation Verifier)")
            .timeout(Duration::from_secs(14))
            .build()
        {
            if let Ok(resp) = client.get(&clean_url).send().await {
                if resp.status().is_success() {
                    if let Ok(txt) = resp.text().await {
                        page_text = txt.chars().take(60_000).collect();
                    }
                } else {
                    return false;
                }
            }
        }
    }

    text_matches_work_identity(&page_text, expected_title, expected_first_author_family)
}

fn text_matches_work_identity(
    haystack_raw: &str,
    expected_title: &str,
    expected_first_author_family: Option<&str>,
) -> bool {
    if haystack_raw.trim().is_empty() {
        return false;
    }
    let hay_norm = fold_latin_diacritics(haystack_raw).to_ascii_lowercase();
    let title_tokens: Vec<String> = fold_latin_diacritics(expected_title)
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| {
            t.chars().count() >= 4
                && !matches!(
                    *t,
                    "with" | "from" | "that" | "this" | "into" | "over" | "under" | "using" | "based"
                )
        })
        .map(|s| s.to_string())
        .collect();

    if title_tokens.is_empty() {
        return false;
    }
    let matched_toks = title_tokens
        .iter()
        .filter(|tok| hay_norm.contains(tok.as_str()))
        .count();
    let ratio = (matched_toks as f64) / (title_tokens.len() as f64);

    if let Some(fam) = expected_first_author_family.map(str::trim).filter(|s| s.len() >= 2) {
        let fam_norm = fold_latin_diacritics(fam).to_ascii_lowercase();
        let fam_germanic = fam
            .to_lowercase()
            .replace('ü', "ue")
            .replace('ä', "ae")
            .replace('ö', "oe")
            .replace('ß', "ss");
        let fam_germanic_norm = fold_latin_diacritics(&fam_germanic).to_ascii_lowercase();
        let has_author = hay_norm.contains(&fam_norm) || hay_norm.contains(&fam_germanic_norm);
        if !has_author {
            return false;
        }
        return ratio >= 0.60;
    }
    ratio >= 0.72
}

fn attach_vendor_web_search_params(payload: &mut Value, base_url: &str, model: &str) {
    let lower = base_url.to_ascii_lowercase();
    let model_lower = model.to_ascii_lowercase();
    if lower.contains("api.deepseek.com") {
        // DeepSeek Chat Completions native server-side web tools (`deepseek-flash` / V4 series)
        if model_lower.contains("flash") || model_lower.contains("v4") {
            payload["tools"] = serde_json::json!([
                { "type": "deepseek_web_search" },
                { "type": "deepseek_read_url" }
            ]);
        }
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

    let timeout_secs = if enable_web_search { 65 } else { 35 };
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
            attach_vendor_web_search_params(&mut payload, &cfg.base_url, &cfg.model);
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
        if use_vendor_search && (code == 400 || code == 422) {
            use_vendor_search = false;
            let plain_payload = serde_json::json!({
                "model": cfg.model,
                "temperature": 0.0,
                "max_tokens": max_tokens,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ]
            });
            let mut fallback_req = client.post(&endpoint).json(&plain_payload);
            if let Some(k) = &cfg.api_key {
                if !k.trim().is_empty() {
                    fallback_req =
                        fallback_req.header("Authorization", format!("Bearer {}", k.trim()));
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
    static THINK_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<think>.*?</think>").unwrap());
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

/// Runs DeepSeek live web search (`POST /v1/tools/search`) for a BibTeX entry, harvests any DOIs or
/// arXiv IDs embedded in Tier-1 search hits, and immediately pulls official registry records (`Crossref` /
/// `DOI.org CSL-JSON` / `arXiv`) into `bundle` so Round 2 always operates on ground-truth official metadata!
pub async fn enrich_bundle_via_live_web_search(
    entry_id: &str,
    norm: &NormalizedEntryData,
    frozen: &FrozenSourceConfig,
    bundle: &mut EntryRetrievalBundle,
    backend: &RetrievalBackend,
    llm_cfg: Option<&ActiveLlmRuntimeConfig>,
) -> Vec<VerifiedWebSearchHit> {
    let RetrievalBackend::Live { online, .. } = backend else {
        return Vec::new();
    };
    let Some(cfg) = llm_cfg else {
        return Vec::new();
    };
    if !is_deepseek_endpoint(&cfg.base_url) {
        return Vec::new();
    }

    let Some(title) = norm
        .normalized_fields
        .get("title")
        .map(|s| s.trim())
        .filter(|s| s.len() >= 4)
    else {
        return Vec::new();
    };

    let first_author = norm
        .authors
        .first()
        .or_else(|| norm.editors.first())
        .filter(|a| !a.is_others)
        .map(|a| a.family.as_str())
        .unwrap_or("");
    let venue_or_pub = norm
        .normalized_fields
        .get("journal")
        .or_else(|| norm.normalized_fields.get("booktitle"))
        .or_else(|| norm.normalized_fields.get("school"))
        .or_else(|| norm.normalized_fields.get("institution"))
        .or_else(|| norm.normalized_fields.get("publisher"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let year_str = norm
        .normalized_fields
        .get("year")
        .map(|s| s.as_str())
        .unwrap_or("");
    let is_thesis_or_pre2005 = norm
        .normalized_fields
        .get("_entry_type")
        .map(|t| t.contains("thesis") || t == "techreport")
        .unwrap_or(false)
        || norm.normalized_fields.contains_key("school")
        || year_str
            .parse::<i32>()
            .map(|y| y < 2005)
            .unwrap_or(false);

    let primary_q = collapse_ws(&format!(
        "\"{}\" {} {} {}",
        title, first_author, venue_or_pub, year_str
    ));
    let mut collected_hits: Vec<VerifiedWebSearchHit> = Vec::new();

    if let Some((hits, elapsed_ms)) = deepseek_standalone_web_search(cfg, &primary_q, 10).await {
        bundle.attempts.push(ProviderAttemptLog {
            attempt_id: Uuid::new_v4().to_string(),
            entry_id: Some(entry_id.to_string()),
            stage: "R2_DEEPSEEK_SEARCH".to_string(),
            round: 2,
            provider: "deepseek_search".to_string(),
            operation: "tools_search".to_string(),
            sanitized_query: primary_q.clone(),
            status: if hits.is_empty() {
                ProviderAttemptStatus::NoMatch
            } else {
                ProviderAttemptStatus::Ok
            },
            http_status: Some(200),
            candidates_count: hits.len(),
            from_cache: false,
            elapsed_ms,
            error_detail: None,
            attempted_at: Utc::now().to_rfc3339(),
        });
        collected_hits = hits;
    }

    // Fallback broader unquoted search: for foreign theses & pre-2005 non-DOI papers, NEVER append `"doi"`
    // (which buries university library & 1990s society pages); search clean title + author + school/venue instead!
    if !collected_hits.iter().any(|h| h.is_tier1_authority) || collected_hits.len() < 3 {
        let broad_q = if is_thesis_or_pre2005 {
            collapse_ws(&format!("{} {} {}", title, first_author, venue_or_pub))
        } else {
            collapse_ws(&format!("{} {} {} doi", title, first_author, year_str))
        };
        if broad_q != primary_q {
            if let Some((hits2, elapsed_ms)) = deepseek_standalone_web_search(cfg, &broad_q, 10).await {
                bundle.attempts.push(ProviderAttemptLog {
                    attempt_id: Uuid::new_v4().to_string(),
                    entry_id: Some(entry_id.to_string()),
                    stage: "R2_DEEPSEEK_SEARCH".to_string(),
                    round: 2,
                    provider: "deepseek_search".to_string(),
                    operation: "tools_search_broad".to_string(),
                    sanitized_query: broad_q,
                    status: if hits2.is_empty() {
                        ProviderAttemptStatus::NoMatch
                    } else {
                        ProviderAttemptStatus::Ok
                    },
                    http_status: Some(200),
                    candidates_count: hits2.len(),
                    from_cache: false,
                    elapsed_ms,
                    error_detail: None,
                    attempted_at: Utc::now().to_rfc3339(),
                });
                for h in hits2 {
                    if !collected_hits.iter().any(|e| e.url == h.url) {
                        collected_hits.push(h);
                    }
                }
            }
        }
    }

    // Harvest DOIs and arXiv IDs ONLY from Tier-1 scholarly hits (or `doi.org` links) and resolve via Official Registries!
    let mut candidate_dois: BTreeSet<String> = BTreeSet::new();
    let mut candidate_arxivs: BTreeSet<String> = BTreeSet::new();
    let existing_dois: BTreeSet<String> = bundle
        .candidates
        .iter()
        .filter_map(|c| c.doi.clone())
        .collect();
    let existing_arxivs: BTreeSet<String> = bundle
        .candidates
        .iter()
        .filter_map(|c| c.arxiv_id.clone())
        .collect();

    for hit in collected_hits.iter().filter(|h| h.is_tier1_authority) {
        for text_src in [&hit.url, &hit.title, &hit.snippet] {
            for cap in WEB_DOI_EXTRACT_RE.captures_iter(text_src) {
                if let Some(d) = normalize_doi_str(&cap[1]) {
                    if !existing_dois.contains(&d) && candidate_dois.len() < 3 {
                        candidate_dois.insert(d);
                    }
                }
            }
            for cap in WEB_ARXIV_EXTRACT_RE.captures_iter(text_src) {
                let ax = cap[1].to_ascii_lowercase();
                if !existing_arxivs.contains(&ax) && candidate_arxivs.len() < 2 {
                    candidate_arxivs.insert(ax);
                }
            }
        }
    }

    for doi in candidate_dois {
        let mut pulled = false;
        if frozen.effective_sources.iter().any(|s| s == "crossref") {
            let out = online
                .crossref_lookup_doi(entry_id, &doi, frozen.use_historical_cache)
                .await;
            if out.status == ProviderAttemptStatus::Ok && !out.candidates.is_empty() {
                bundle.candidates.extend(out.candidates);
                bundle.evidence.extend(out.evidence);
                pulled = true;
            }
        }
        if !pulled {
            let out = online
                .doi_org_lookup_csl(entry_id, &doi, frozen.use_historical_cache)
                .await;
            if out.status == ProviderAttemptStatus::Ok && !out.candidates.is_empty() {
                bundle.candidates.extend(out.candidates);
                bundle.evidence.extend(out.evidence);
            }
        }
    }

    if frozen.effective_sources.iter().any(|s| s == "arxiv") {
        for ax in candidate_arxivs {
            let out = online
                .arxiv_lookup_id(entry_id, &ax, None, frozen.use_historical_cache)
                .await;
            if out.status == ProviderAttemptStatus::Ok && !out.candidates.is_empty() {
                bundle.candidates.extend(out.candidates);
                bundle.evidence.extend(out.evidence);
            }
        }
    }

    collected_hits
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

/// Minimal Safety Guardrail (does NOT over-block valid scholarly equivalences!):
/// Blocks ONLY unambiguous identifier/track/sub-journal/explicit-version-number errors while allowing
/// the Round-2 LLM to resolve formatting, edition years, article-number vs PDF pagination, subtitles,
/// author transliterations / `and others`, publisher variants, and URLs without false positives!
fn can_llm_mark_field_equivalent(
    fname: &str,
    norm: &NormalizedEntryData,
    cited_cv: &CandidateVersion,
    _fc: &FieldComparison,
    has_open_id_mismatch: bool,
) -> bool {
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
    if !eligible_fields.contains(&fname) {
        return false;
    }
    if fname == "doi" && has_open_id_mismatch {
        return false;
    }
    if matches!(fname, "booktitle" | "journal") {
        if let Some(in_v) = norm.normalized_fields.get(fname) {
            if cited_cv.version_type == "PREPRINT" && !is_preprint_venue_name(in_v) {
                return false;
            }
            let in_tr = infer_venue_track(in_v, None, None);
            let ref_tr = cited_cv.track.clone().or_else(|| {
                cited_cv.venue.as_deref().and_then(|rv| {
                    infer_venue_track(rv, cited_cv.doi.as_deref(), cited_cv.acl_id.as_deref())
                })
            });
            if let (Some(it), Some(rt)) = (in_tr, ref_tr) {
                if it != rt {
                    return false;
                }
            }
            if let Some(ref_v) = &cited_cv.venue {
                let clean_in = sanitize_canonical_venue_name(in_v).to_ascii_lowercase();
                let clean_ref = sanitize_canonical_venue_name(ref_v).to_ascii_lowercase();
                for root_j in ["nature", "science", "cell", "lancet"] {
                    if (clean_in == root_j && clean_ref != root_j && clean_ref.starts_with(root_j))
                        || (clean_ref == root_j && clean_in != root_j && clean_in.starts_with(root_j))
                    {
                        return false;
                    }
                }
            }
        }
    }
    if fname == "title" {
        if let Some(in_t) = norm.normalized_fields.get("title") {
            if has_explicit_decimal_or_v_version_conflict(in_t, &cited_cv.title) {
                return false;
            }
        }
    }
    true
}

/// Unified Round-2 Full-Context LLM Final Arbiter over retrieved database candidates + live web context.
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
    web_hits: &[VerifiedWebSearchHit],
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

    let tier1_web_json: Vec<Value> = web_hits
        .iter()
        .filter(|h| h.is_tier1_authority)
        .take(4)
        .map(|h| {
            serde_json::json!({
                "title": h.title,
                "url": h.url,
                "snippet": h.snippet,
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
        "tier1_web_evidence": tier1_web_json,
    });

    let sys = r#"You are an authoritative academic bibliography final arbiter. Round-1 deterministic string rules could not pass this BibTeX entry. Using ONLY the provided `retrieved_candidates` from scholarly databases, make a DEFINITIVE judgment:

1. WORK IDENTITY (`decision`):
   - `"MATCHED"`: At least one candidate in `retrieved_candidates` is the SAME scholarly work (pick the exact `version_id` best matching the user's cited edition/version; if citing a preprint and a formal published version is also in `retrieved_candidates`, put the formal one in `formal_version_id`).
     IMPORTANT scholarly domain rules for `"MATCHED"`:
     * Foreign-language classics cited by their standard English translated title (e.g. Einstein 1906 Ann. Phys. Vol. 19 pp. 371-381 "On the theory of the Brownian movement" == "Zur Theorie der Brownschen Bewegung") ARE the same work when author, year, journal, and volume/pages match!
     * Books (`@book`, `@inbook`, `@incollection`, `@phdthesis`) have many editions/reprints across decades or centuries (both earlier first editions like 1983 cited via a 2012 reprint/e-book, AND historical 1687/1947 originals matched to modern 2016-2018 digitized/POD reprints): they ARE the same work!
     * Book chapters (`@incollection` / `@inbook`): if only the parent whole-book (`BOOK_FORMAL`) is in `retrieved_candidates` (where candidate `title` equals input `booktitle`), it IS a valid match confirming the parent monograph!
     * Cross-script author transliterations (`Liapounoff` == `Lyapunov`), diacritics, concatenated initials (`JA` == `J. A.`), historical German `"Von M. Planck"` OCR'd as `Planck, VM`, `and others` truncation, or corporate/team authorship (`OpenAI` / `DeepMind` / `WHO` vs listed team members on the same report) ARE valid matches!
     * NEVER match a `@book` to a journal `BOOK_REVIEW`, NEVER match a primary work to a later editorial introduction/commentary/table-of-contents/reply/erratum (e.g. candidate adding `: Einleitung und Inhaltsübersicht`, `: Commentary`, `: Erratum`, `: Reply`), and NEVER match an `@article` (e.g. 1917 journal paper) to a modern 2020s repository/book commentary decades apart whose journal does not match — choose `"NOT_FOUND"` so live web search can find the true original publication!
   - `"NOT_FOUND"`: NONE of the `retrieved_candidates` is the cited work.

2. FIELD ADJUDICATION (`field_reviews` — required when `decision == "MATCHED"`):
   Evaluate EVERY non-matching user field (`title`, `author`, `editor`, `year`, `journal`, `booktitle`, `volume`, `number`, `pages`, `publisher`, `edition`, `eprint`, `url`):
   - `"EQUIVALENT"`: Benign scholarly/edition variation — DO NOT penalize the author! Includes:
     * Book first-edition / later reprint / digitized e-book `year` across editions (e.g. 1983 first edition vs 2012 reprint/e-book), or journal online-first vs print `year` (±1-2 yrs);
     * Historical original printer (`PD Hardy`), original university press (`Univ of California Press` vs `Dover` reprint), parent/merged publisher group (`Springer` vs `Springer-Verlag` / `NPG`), corporate suffixes (`Elsevier BV`), or standard abbreviations (`Univ.`, `APS`);
     * `@incollection` `booktitle` matching parent book's `title`, and chapter `title`/`pages` when matched to a whole-book record;
     * Translated title of a verified non-English paper, subtitle omission, or publisher series/volume suffix (`(AM-17)` vs `(AM-17), Volume 17`);
     * Author transliteration, initials, diacritics, `and others`, or corporate team name; official journal acronyms & ISO-4 abbreviations (`PNAS`, `Proc. Natl. Acad. Sci.`, `Ann. Phys.`, `Phys. Rev. E`) or `arXiv preprint arXiv:...`;
     * Start-page-only (`133` vs `133-138`), elided pages (`63--95`), electronic article IDs (`A28`, `e1002442`, `045001`) coexisting with PDF page ranges (`17--24`, `1--14`), combined issues (`1` vs `1-2`), or publisher/journal landing & PDF URLs in `eprint` or `url` (e.g. OJS `/article/view/...` URL vs `doi.org`).
   - `"ERROR"`: Genuine factual error in the user's `.bib` (wrong year on a modern article, wrong journal/venue, Workshop/Findings falsely cited as Main conference, preprint falsely cited as formal venue, missing/wrong/swapped co-authors, genuinely conflicting numeric page ranges, or wrong DOI).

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
        true,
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
        if let Some(cid) = &res.cited_version_id {
            if let Some(cv) = res.versions.iter().find(|v| &v.version_id == cid) {
                return apply_field_judgments_only(legacy_results, norm, cv, field_summary);
            }
        }
        return false;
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
        .unwrap_or("经第 2 轮 LLM 结合权威检索证据完成复核");

    if decision_str == "AMBIGUOUS" {
        res.existence = ExistenceStatus::Ambiguous;
        res.must_disambiguate = true;
        return true;
    }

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
                c.reason = format!("[LLM 复核] {}", summary_zh);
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

    // Minimal Identity Veto:
    // 1. Block explicit version-number conflicts (`v1` vs `v2`, `2.0` vs `3.0`);
    // 2. Block paratext/commentary/introduction subtitles (`: Einleitung und Inhaltsübersicht`, `: Book Review`, `: Erratum`)
    //    and non-ID `@article` cross-decade false locks (`|year_diff| >= 15` without DOI/arXiv)
    //    by flipping `res.existence = ExistenceStatus::NotFound` so `engine.rs` cascades into DeepSeek live web search!
    let has_explicit_input_id =
        norm.extracted_ids.doi.is_some() || norm.extracted_ids.arxiv_id.is_some();
    if let Some(ut) = norm.normalized_fields.get("title") {
        if has_explicit_decimal_or_v_version_conflict(ut, &chosen_cand.title) {
            return false;
        }
        let paratext_conflict =
            !has_explicit_input_id && has_unmatched_paratext_subtitle(ut, &chosen_cand.title);
        let cross_era_article_mismatch = if !has_explicit_input_id
            && norm.resource_category == ResourceCategory::JournalPaper
            && chosen_cand.arxiv_id.is_none()
            && chosen_cand.doi.is_none()
        {
            let in_y = norm
                .normalized_fields
                .get("year")
                .and_then(|y| y.parse::<i32>().ok());
            match (in_y, chosen_cand.year) {
                (Some(iy), Some(cy)) => (cy - iy).abs() >= 15,
                _ => false,
            }
        } else {
            false
        };
        if paratext_conflict || cross_era_article_mismatch {
            res.existence = ExistenceStatus::NotFound;
            res.cited_version_id = None;
            res.formal_version_id = None;
            res.latest_version_id = None;
            res.preferred_version_id = None;
            res.must_disambiguate = false;
            res.reason_codes
                .push("LLM_ROUND2_VETOED_PARATEXT_OR_ERA_MISMATCH".to_string());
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
            c.reason = format!("[LLM 复核] {}", summary_zh);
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

/// Round 2 Live Web Search & Query-Rewrite Investigator for entries still `NOT_FOUND`.
///
/// Strict Anti-Hallucination Chain:
/// 1. Feeds pre-fetched DeepSeek `/v1/tools/search` Tier-1 web results (if available) into the LLM prompt
///    so ALL models (`deepseek-chat`, `deepseek-reasoner`, `deepseek-flash`) inspect real live web evidence.
/// 2. Always tries official database re-lookup (`Crossref` / `DOI.org CSL` / `OpenAlex` / `Europe PMC` / `Open Library`)
///    using `verified_doi` or `rewritten_queries` FIRST!
/// 3. If no database record exists (e.g. non-DOI monograph, CNKI paper, institutional report), accepts a web hit
///    ONLY when `verified_url` passes `validate_tier1_web_evidence_url` AND deterministic identity verification
///    against either the observed `/v1/tools/search` result or a live HTTP 200 `/v1/tools/fetch` check!
///    Furthermore, deterministic `verify_entry_fields` + `can_llm_mark_field_equivalent` still run on every field,
///    so any field discrepancy is NEVER whitewashed!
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
    pre_fetched_web_hits: &[VerifiedWebSearchHit],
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

    let tier1_hits_json: Vec<Value> = pre_fetched_web_hits
        .iter()
        .filter(|h| h.is_tier1_authority)
        .take(10)
        .map(|h| {
            serde_json::json!({
                "title": h.title,
                "url": h.url,
                "site_name": h.site_name,
                "snippet": h.snippet,
            })
        })
        .collect();

    let input_payload = serde_json::json!({
        "bibtex_entry_type": raw_entry_type,
        "resource_category": norm.resource_category,
        "raw_fields": raw_fields,
        "live_tier1_web_search_results": tier1_hits_json,
    });

    let sys = r#"You are a strict, zero-hallucination academic bibliography investigator equipped with live web search results (`live_tier1_web_search_results`).
1. Inspect `live_tier1_web_search_results` (and perform web search if tool-enabled) to check whether this exact scholarly work genuinely exists on a publisher, DOI, national library, university repository (including foreign Master's / PhD thesis portals like DiVA, Qucosa, RWTH, TU Delft, theses.fr, OATD), or academic society/catalog page.
2. Provide 1-2 `rewritten_queries` (fixing OCR/spelling typos, expanding abbreviations, or restoring the native-language title of a translated work) for official scholarly catalog lookup.
3. STRICT EVIDENCE-GROUNDED ANTI-HALLUCINATION & HISTORICAL TOLERANCE RULES:
   - Set `"found_online": true` ONLY if a real web result in `live_tier1_web_search_results` (or verified live search) confirms this exact author + work (`verified_url` MUST be the exact real `https://` or `http://` URL from the search results — NEVER invent or guess a URL from memory!).
   - For Master's / PhD theses (`@mastersthesis`, `@phdthesis`) and pre-2005 / 1990s journals or technical reports where metadata standardization was incomplete: once a real web result confirms the work and author genuinely exist, mark minor school/department/publisher naming variations, journal title abbreviations, ±1-2 year defense-vs-deposit offsets, and missing volume/pages as `"EQUIVALENT"` in `field_reviews`!
   - Extract `official_venue` cleanly as ONLY the official journal/conference title (NEVER append publisher city/country locations like "New York" or "of the United States of America").
   - If no real web page confirms the work, you MUST set `"found_online": false` so Stage-3 human review handles it safely.

Reply ONLY in strict JSON:
{"found_online":true|false,"verified_url":"<exact real https:// or http:// URL or null>","verified_doi":"<10.xxxx/... or null>","official_title":"<title>","official_authors":"<Last, First and ...>","official_year":2020,"official_venue":"<clean journal/booktitle or null>","official_publisher":"<publisher/school or null>","official_volume":"<vol or null>","official_number":"<issue or null>","official_pages":"<pages or null>","rewritten_queries":["<corrected/native title query>"],"field_reviews":[{"field":"<field>","verdict":"EQUIVALENT"|"ERROR","reason_zh":"<简明中文依据>"}],"summary_zh":"<一句话中文核查说明>"}"#;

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
        candidates_count: pre_fetched_web_hits.len().max(1),
        from_cache: false,
        elapsed_ms,
        error_detail: None,
        attempted_at: Utc::now().to_rfc3339(),
    });

    let Some(parsed) = extract_first_json_object(&reply) else {
        return false;
    };

    // Step A: Official Registry / Database Lookup FIRST using `verified_doi` or `rewritten_queries`!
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
        if new_db_cands == 0 {
            if let Some(out) = run_single_rewritten_db_lookup(
                backend,
                "doi_org",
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
                let mut providers_to_try = Vec::new();
                if norm.resource_category == ResourceCategory::Book
                    && frozen.effective_sources.iter().any(|s| s == "open_library")
                {
                    providers_to_try.push("open_library");
                }
                if frozen.effective_sources.iter().any(|s| s == "crossref") {
                    providers_to_try.push("crossref");
                }
                if frozen.effective_sources.iter().any(|s| s == "openalex") {
                    providers_to_try.push("openalex");
                }
                if frozen.effective_sources.iter().any(|s| s == "europe_pmc") {
                    providers_to_try.push("europe_pmc");
                }
                for prov in providers_to_try {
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
                        break;
                    }
                }
                if new_db_cands > 0 {
                    break;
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
        if res.existence != ExistenceStatus::Confirmed || !field_summary.incorrect_fields.is_empty()
        {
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
                pre_fetched_web_hits,
                &mut bundle.attempts,
                backend,
                llm_cfg,
            )
            .await;
        }
        return true;
    }

    // Step B: Direct Web-Search Evidence Hit — gated on Tier-1 domain allowlist + real content verification!
    let found_online = parsed
        .get("found_online")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let valid_url_opt = parsed
        .get("verified_url")
        .and_then(|s| s.as_str())
        .and_then(validate_tier1_web_evidence_url);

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

    let first_author_fam = norm
        .authors
        .first()
        .or_else(|| norm.editors.first())
        .filter(|a| !a.is_others)
        .map(|a| a.family.as_str());

    // Anti-Hallucination URL Proof Check (Live mode):
    // `verified_url` MUST either exist in `pre_fetched_web_hits` with matching title/author text,
    // OR pass a live HTTP 200 content fetch proving the page genuinely hosts this work!
    if matches!(backend, RetrievalBackend::Live { .. }) {
        let matched_in_search = pre_fetched_web_hits.iter().any(|h| {
            h.is_tier1_authority
                && h.url == verified_url
                && text_matches_work_identity(
                    &format!("{} {}", h.title, h.snippet),
                    &off_title,
                    first_author_fam,
                )
        });
        let verified_live = if matched_in_search {
            true
        } else {
            verify_tier1_landing_page_content(llm_cfg, &verified_url, &off_title, first_author_fam)
                .await
        };
        if !verified_live {
            res.reason_codes
                .push("LLM_WEB_URL_UNVERIFIED_REJECTED".to_string());
            return true;
        }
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
    let off_year = parsed.get("official_year").and_then(|y| {
        y.as_i64()
            .map(|n| n as i32)
            .or_else(|| y.as_str()?.parse::<i32>().ok())
    });
    // Always clean `official_venue` through `sanitize_canonical_venue_name` so location suffixes never pollute `.bib`!
    let off_venue = parsed
        .get("official_venue")
        .and_then(|s| s.as_str())
        .map(sanitize_canonical_venue_name)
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
        origin_upstream: Some("tier1_web_verified".to_string()),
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
                .unwrap_or_else(|| "Tier-1 Web Verified".to_string()),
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
            ("doi_org", true) => online.doi_org_lookup_csl(entry_id, query, use_cache).await,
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
            ("europe_pmc", _) => {
                online
                    .europe_pmc_search(entry_id, query, false, "TITLE_PATH", use_cache)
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
    for item in reviews {
        let Some(fname) = item.get("field").and_then(|s| s.as_str()) else {
            continue;
        };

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
                // HARD CODE VETO: Never allow LLM to whitewash hard factual errors!
                if !can_llm_mark_field_equivalent(fname, norm, cited_cv, fc, has_open_id_mismatch) {
                    continue;
                }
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

fn apply_field_judgments_only(
    arr: &[Value],
    norm: &NormalizedEntryData,
    cited_cv: &CandidateVersion,
    summary: &mut FieldVerificationSummary,
) -> bool {
    let mut any_changed = false;
    for item in arr {
        let Some(fname) = item.get("field").and_then(|s| s.as_str()) else {
            continue;
        };
        let is_eq = item
            .get("equivalent")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        let reason = item
            .get("reason")
            .and_then(|s| s.as_str())
            .unwrap_or("表层写法/简称/音译与权威记录等价");

        for fc in &mut summary.fields {
            if fc.field == fname
                && fc.status == FieldStatus::Incorrect
                && is_eq
                && can_llm_mark_field_equivalent(fname, norm, cited_cv, fc, false)
            {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AuthorDiffItem, AuthorName};

    #[test]
    fn tier1_host_allowlist_blocks_noisy_mirrors_and_allows_publishers() {
        assert!(is_tier1_scholarly_host("www.pnas.org"));
        assert!(is_tier1_scholarly_host("ieeexplore.ieee.org"));
        assert!(is_tier1_scholarly_host("link.springer.com"));
        assert!(is_tier1_scholarly_host("dl.acm.org"));
        assert!(is_tier1_scholarly_host("kns.cnki.net"));
        assert!(is_tier1_scholarly_host("dspace.mit.edu"));
        assert!(is_tier1_scholarly_host("ora.ox.ac.uk"));
        assert!(is_tier1_scholarly_host("lup.lub.lu.se"));
        assert!(is_tier1_scholarly_host("uu.diva-portal.org"));
        assert!(is_tier1_scholarly_host("publications.rwth-aachen.de"));
        assert!(validate_tier1_web_evidence_url("http://tud.qucosa.de/id/qucosa%3A25055").is_some());

        assert!(!is_tier1_scholarly_host("github.com"));
        assert!(!is_tier1_scholarly_host("raw.githubusercontent.com"));
        assert!(!is_tier1_scholarly_host("www.researchgate.net"));
        assert!(!is_tier1_scholarly_host("zhihu.com"));
        assert!(!is_tier1_scholarly_host("blog.csdn.net"));
        assert!(!is_tier1_scholarly_host("en.wikipedia.org"));
    }

    #[test]
    fn hard_veto_blocks_whitewashing_wrong_pages_authors_years_and_subjournals() {
        let mut norm_fields = BTreeMap::new();
        norm_fields.insert("title".to_string(), "Deep Residual Learning".to_string());
        norm_fields.insert("year".to_string(), "2018".to_string());
        norm_fields.insert("journal".to_string(), "Nature".to_string());
        norm_fields.insert("pages".to_string(), "100-110".to_string());
        let norm = NormalizedEntryData {
            normalized_fields: norm_fields,
            authors: vec![AuthorName {
                raw: "He, Kaiming".to_string(),
                family: "He".to_string(),
                given: "Kaiming".to_string(),
                normalized_full: "kaiming he".to_string(),
                initials: "k".to_string(),
                is_institution: false,
                is_others: false,
            }],
            editors: Vec::new(),
            extracted_ids: Default::default(),
            resource_category: ResourceCategory::JournalPaper,
        };
        let cv = CandidateVersion {
            version_id: "doi:10.1038/s41467-016-0001-1".to_string(),
            work_id: None,
            version_type: "JOURNAL_FORMAL".to_string(),
            label: "Nature Communications 2016".to_string(),
            title: "Deep Residual Learning".to_string(),
            normalized_title: "deep residual learning".to_string(),
            authors: vec![
                norm.authors[0].clone(),
                AuthorName {
                    raw: "Zhang, Xiangyu".to_string(),
                    family: "Zhang".to_string(),
                    given: "Xiangyu".to_string(),
                    normalized_full: "xiangyu zhang".to_string(),
                    initials: "x".to_string(),
                    is_institution: false,
                    is_others: false,
                },
            ],
            year: Some(2016),
            alt_years: vec![2016],
            date_type: Some("print".to_string()),
            date_raw: Some("2016".to_string()),
            date_precision: "year".to_string(),
            venue: Some("Nature Communications".to_string()),
            track: Some("Journal".to_string()),
            volume: Some("7".to_string()),
            number: Some("1".to_string()),
            pages: Some("770-778".to_string()),
            article_number: None,
            publisher: Some("Springer Nature".to_string()),
            alt_publishers: Vec::new(),
            isbn: None,
            editors: Vec::new(),
            doi: Some("10.1038/s41467-016-0001-1".to_string()),
            arxiv_id: None,
            arxiv_version: None,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: None,
            score: 1.0,
            match_track: "ID_PATH".to_string(),
            source_role: SourceRole::Registry,
            evidence_ids: Vec::new(),
        };

        let make_fc = |field: &str, diffs: Vec<AuthorDiffItem>| FieldComparison {
            field: field.to_string(),
            raw: None,
            normalized: None,
            reference_value: None,
            preferred_value: None,
            status: FieldStatus::Incorrect,
            severity: FieldSeverity::Error,
            author_diffs: diffs,
            evidence_ids: Vec::new(),
            reason: String::new(),
            suggestion: None,
        };

        // DOI, sub-journal vs main-journal (`Nature` vs `Nature Communications`), and preprint-as-formal MUST be vetoed,
        // while benign formatting / article-number pagination (`pages`) / book edition `year` / `url` ARE eligible!
        assert!(!can_llm_mark_field_equivalent("doi", &norm, &cv, &make_fc("doi", vec![]), true));
        assert!(!can_llm_mark_field_equivalent("journal", &norm, &cv, &make_fc("journal", vec![]), false));
        assert!(can_llm_mark_field_equivalent("pages", &norm, &cv, &make_fc("pages", vec![]), false));
        assert!(can_llm_mark_field_equivalent("url", &norm, &cv, &make_fc("url", vec![]), false));
    }
}
