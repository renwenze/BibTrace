use crate::models::{
    CandidateVersion, CoverageStatus, EvidenceRecord, FrozenSourceConfig, ProviderAttemptLog,
    ProviderAttemptStatus, ResourceCategory,
};
use crate::normalize::{
    author_sequence_f1, canonical_title_for_match, title_similarity, NormalizedEntryData,
};
use crate::providers::acl_local::AclLocalIndex;
use crate::providers::online::OnlineProviders;
use crate::providers::{MockProviderTransport, ProviderCallOutcome};
use chrono::Utc;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone)]
pub enum RetrievalBackend {
    Live {
        online: OnlineProviders,
        acl: AclLocalIndex,
    },
    Mock {
        transport: MockProviderTransport,
        acl: Option<AclLocalIndex>,
    },
}

pub struct EntryRetrievalBundle {
    pub candidates: Vec<CandidateVersion>,
    pub evidence: Vec<EvidenceRecord>,
    pub attempts: Vec<ProviderAttemptLog>,
    pub coverage: CoverageStatus,
    pub version_search_status: String,
    pub recovered_title_from_id: Option<String>,
    pub skipped_required_reasons: Vec<String>,
}

struct RetrievalCollector {
    entry_id: String,
    candidates: Vec<CandidateVersion>,
    evidence: Vec<EvidenceRecord>,
    attempts: Vec<ProviderAttemptLog>,
    skipped_required_reasons: Vec<String>,
}

impl RetrievalCollector {
    fn new(entry_id: &str) -> Self {
        Self {
            entry_id: entry_id.to_string(),
            candidates: Vec::new(),
            evidence: Vec::new(),
            attempts: Vec::new(),
            skipped_required_reasons: Vec::new(),
        }
    }

    fn record(&mut self, stage: &str, round: u32, out: ProviderCallOutcome, is_required: bool) {
        if is_required
            && matches!(
                out.status,
                ProviderAttemptStatus::SkippedByUser | ProviderAttemptStatus::Disabled
            )
        {
            if let Some(d) = &out.error_detail {
                self.skipped_required_reasons.push(d.clone());
            }
        }
        self.attempts.push(ProviderAttemptLog {
            attempt_id: Uuid::new_v4().to_string(),
            entry_id: Some(self.entry_id.clone()),
            stage: stage.to_string(),
            round,
            provider: out.provider,
            operation: out.operation,
            sanitized_query: out.sanitized_query,
            status: out.status,
            http_status: out.http_status,
            candidates_count: out.candidates.len(),
            from_cache: out.from_cache,
            elapsed_ms: out.elapsed_ms,
            error_detail: out.error_detail,
            attempted_at: Utc::now().to_rfc3339(),
        });
        self.candidates.extend(out.candidates);
        self.evidence.extend(out.evidence);
    }
}

/// Executes R1 (Identifier) -> R2 (Independent Title) -> R3 (Expanded Recall) -> R4 (Formal Version Chase),
/// strictly obeying the frozen `run_sources` policy (zero calls and zero cache reads for disabled sources, Sec 2.3/4.1).
pub async fn retrieve_for_entry(
    entry_id: &str,
    norm: &NormalizedEntryData,
    frozen: &FrozenSourceConfig,
    backend: &RetrievalBackend,
) -> EntryRetrievalBundle {
    let effective: BTreeSet<&str> = frozen.effective_sources.iter().map(|s| s.as_str()).collect();
    let local_only = frozen.fallback_policy == "local_only";
    let use_cache = frozen.use_historical_cache;

    let mut seen_queries: BTreeSet<String> = BTreeSet::new();
    let mut col = RetrievalCollector::new(entry_id);

    let is_enabled = |p: &str| -> bool {
        if p != "acl_local" && local_only {
            return false;
        }
        effective.contains(p)
    };

    // =========================================================================
    // R1: Identifier Lookup (Check every extracted ID, preserving conflicts)
    // =========================================================================
    let mut all_dois = Vec::new();
    if let Some(d) = &norm.extracted_ids.doi {
        all_dois.push(d.clone());
    }
    for ed in &norm.extracted_ids.extra_dois {
        if !all_dois.contains(ed) {
            all_dois.push(ed.clone());
        }
    }

    for doi in &all_dois {
        let is_arxiv_doi = doi.starts_with("10.48550/arxiv.");
        let is_acl_doi = doi.starts_with("10.18653/v1/");
        let is_ieee_doi = doi.starts_with("10.1109/");

        if is_acl_doi && is_enabled("acl_local") {
            let qk = format!("acl_local:id:{}", doi);
            if seen_queries.insert(qk) {
                let out = call_lookup_id(backend, "acl_local", entry_id, doi, None, use_cache).await;
                col.record("R1_ID", 1, out, true);
            }
        }

        if is_ieee_doi && is_enabled("ieee") {
            let qk = format!("ieee:id:{}", doi);
            if seen_queries.insert(qk) {
                let out = call_lookup_id(backend, "ieee", entry_id, doi, None, use_cache).await;
                col.record("R1_ID", 1, out, false);
            }
        }

        if is_arxiv_doi {
            if is_enabled("datacite") {
                let qk = format!("datacite:id:{}", doi);
                if seen_queries.insert(qk) {
                    let out =
                        call_lookup_id(backend, "datacite", entry_id, doi, None, use_cache).await;
                    col.record("R1_ID", 1, out, true);
                }
            }
        } else if is_enabled("crossref") {
            let qk = format!("crossref:id:{}", doi);
            if seen_queries.insert(qk) {
                let out = call_lookup_id(backend, "crossref", entry_id, doi, None, use_cache).await;
                let missed = out.status == ProviderAttemptStatus::NoMatch;
                col.record("R1_ID", 1, out, true);
                if missed && is_enabled("datacite") {
                    let qk_dc = format!("datacite:id:{}", doi);
                    if seen_queries.insert(qk_dc) {
                        let dc_out =
                            call_lookup_id(backend, "datacite", entry_id, doi, None, use_cache)
                                .await;
                        let dc_missed = dc_out.status == ProviderAttemptStatus::NoMatch;
                        col.record("R1_ID", 1, dc_out, false);
                        if dc_missed {
                            let qk_do = format!("doi_org:id:{}", doi);
                            if seen_queries.insert(qk_do) {
                                let do_out = call_lookup_id(
                                    backend, "doi_org", entry_id, doi, None, use_cache,
                                )
                                .await;
                                col.record("R1_ID", 1, do_out, false);
                            }
                        }
                    }
                } else if missed {
                    let qk_do = format!("doi_org:id:{}", doi);
                    if seen_queries.insert(qk_do) {
                        let do_out =
                            call_lookup_id(backend, "doi_org", entry_id, doi, None, use_cache)
                                .await;
                        col.record("R1_ID", 1, do_out, false);
                    }
                }
            }
        } else if is_enabled("openalex") {
            let qk = format!("openalex:id:{}", doi);
            if seen_queries.insert(qk) {
                let out = call_lookup_id(backend, "openalex", entry_id, doi, None, use_cache).await;
                col.record("R1_ID", 1, out, true);
            }
        } else if !is_acl_doi {
            col.record(
                "R1_ID",
                1,
                ProviderCallOutcome::skipped(
                    "crossref",
                    "lookup_id",
                    doi,
                    ProviderAttemptStatus::SkippedByUser,
                    "SKIPPED_BY_USER: DOI verification providers disabled",
                ),
                true,
            );
        }
    }

    if let Some(acl_id) = &norm.extracted_ids.acl_id {
        if is_enabled("acl_local") {
            let qk = format!("acl_local:id:{}", acl_id.to_lowercase());
            if seen_queries.insert(qk) {
                let out =
                    call_lookup_id(backend, "acl_local", entry_id, acl_id, None, use_cache).await;
                col.record("R1_ID", 1, out, true);
            }
        }
    }

    if let Some(arxiv_base) = &norm.extracted_ids.arxiv_id {
        if is_enabled("arxiv") {
            if let Some(ver) = &norm.extracted_ids.arxiv_version {
                let qk_v = format!("arxiv:id:{}{}", arxiv_base.to_lowercase(), ver);
                if seen_queries.insert(qk_v) {
                    let out_v = call_lookup_id(
                        backend,
                        "arxiv",
                        entry_id,
                        arxiv_base,
                        Some(ver.as_str()),
                        use_cache,
                    )
                    .await;
                    col.record("R1_ID", 1, out_v, true);
                }
            }
            let qk_base = format!("arxiv:id:{}", arxiv_base.to_lowercase());
            if seen_queries.insert(qk_base) {
                let out_b =
                    call_lookup_id(backend, "arxiv", entry_id, arxiv_base, None, use_cache).await;
                col.record("R1_ID", 1, out_b, norm.extracted_ids.arxiv_version.is_none());
            }
        } else {
            col.record(
                "R1_ID",
                1,
                ProviderCallOutcome::skipped(
                    "arxiv",
                    "lookup_id",
                    arxiv_base,
                    ProviderAttemptStatus::SkippedByUser,
                    "SKIPPED_BY_USER: arXiv provider disabled",
                ),
                true,
            );
        }
    }

    if let Some(isbn) = &norm.extracted_ids.isbn {
        if is_enabled("open_library") {
            let qk = format!("open_library:id:{}", isbn);
            if seen_queries.insert(qk) {
                let out =
                    call_lookup_id(backend, "open_library", entry_id, isbn, None, use_cache).await;
                col.record("R1_ID", 1, out, false);
            }
        }
    }

    let user_title = norm
        .normalized_fields
        .get("title")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut recovered_title_from_id: Option<String> = None;
    let effective_title = match &user_title {
        Some(t) => Some(t.clone()),
        None => {
            if let Some(first_cand) = col.candidates.first() {
                recovered_title_from_id = Some(first_cand.title.clone());
                Some(first_cand.title.clone())
            } else {
                None
            }
        }
    };

    // =========================================================================
    // R2: Independent Title Query (Mandatory whenever title exists, Sec 4.1!)
    //     IMPORTANT: Short-circuit ONLY when a candidate achieves strong title + author + type match!
    //     Low-similarity CS noise from DBLP or book-reviews from unfiltered Crossref MUST NOT
    //     block Crossref / OpenAlex / Europe PMC / Open Library!
    // =========================================================================
    if let Some(title_q) = &effective_title {
        let mut r2_executed = false;
        let is_whole_book = norm.resource_category == ResourceCategory::Book;
        let is_book_chapter = norm.resource_category == ResourceCategory::BookChapter;
        let is_book_like = is_whole_book || is_book_chapter;
        let first_author_family: Option<String> = norm
            .authors
            .first()
            .or_else(|| norm.editors.first())
            .filter(|a| !a.is_others)
            .map(|a| a.family.clone())
            .filter(|s| !s.trim().is_empty());

        if is_book_chapter {
            // Dedicated Book-Chapter Pipeline (`@incollection` / `@inbook`):
            // Search chapter-aware Crossref (`book-chapter` with `chapter_title + booktitle + author`) & OpenAlex FIRST,
            // then also verify parent `booktitle` in Open Library / Crossref book search if no chapter DOI hit!
            let parent_bt = norm
                .normalized_fields
                .get("booktitle")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty());
            if is_enabled("crossref") {
                let qk = format!(
                    "crossref:chapter:{}:{}",
                    canonical_title_for_match(title_q),
                    parent_bt.map(canonical_title_for_match).unwrap_or_default()
                );
                if seen_queries.insert(qk) {
                    let out = call_search_book_chapter(
                        backend,
                        entry_id,
                        title_q,
                        parent_bt,
                        first_author_family.as_deref(),
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
            }
            if !has_strong_valid_title_hit(&col.candidates, title_q, norm) && is_enabled("openalex") {
                let qk = format!("openalex:title:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "openalex",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
            }
            // Fallback: verify parent book (`booktitle`) when the chapter itself has no standalone DOI
            if !has_strong_valid_title_hit(&col.candidates, title_q, norm) {
                let book_q = parent_bt.unwrap_or(title_q.as_str());
                let do_ol = is_enabled("open_library")
                    && seen_queries.insert(format!("open_library:book:{}", canonical_title_for_match(book_q)));
                let do_cr = is_enabled("crossref")
                    && parent_bt.is_some()
                    && seen_queries.insert(format!("crossref:book:{}", canonical_title_for_match(book_q)));
                match (do_ol, do_cr) {
                    (true, true) => {
                        let (out_ol, out_cr) = tokio::join!(
                            call_search_book(
                                backend,
                                "open_library",
                                entry_id,
                                book_q,
                                first_author_family.as_deref(),
                                "TITLE_PATH",
                                use_cache,
                            ),
                            call_search_book(
                                backend,
                                "crossref",
                                entry_id,
                                book_q,
                                first_author_family.as_deref(),
                                "TITLE_PATH",
                                use_cache,
                            )
                        );
                        col.record("R2_TITLE", 1, out_ol, !r2_executed);
                        r2_executed = true;
                        col.record("R2_TITLE", 1, out_cr, !r2_executed);
                    }
                    (true, false) => {
                        let out = call_search_book(
                            backend,
                            "open_library",
                            entry_id,
                            book_q,
                            first_author_family.as_deref(),
                            "TITLE_PATH",
                            use_cache,
                        )
                        .await;
                        col.record("R2_TITLE", 1, out, !r2_executed);
                        r2_executed = true;
                    }
                    (false, true) => {
                        let out = call_search_book(
                            backend,
                            "crossref",
                            entry_id,
                            book_q,
                            first_author_family.as_deref(),
                            "TITLE_PATH",
                            use_cache,
                        )
                        .await;
                        col.record("R2_TITLE", 1, out, !r2_executed);
                        r2_executed = true;
                    }
                    (false, false) => {}
                }
            }
        } else if is_whole_book {
            // Dedicated Monograph Pipeline (`@book`): parallel fan-out across Open Library + Crossref `type:book`!
            let do_ol = is_enabled("open_library")
                && seen_queries.insert(format!("open_library:book:{}", canonical_title_for_match(title_q)));
            let do_cr = is_enabled("crossref")
                && seen_queries.insert(format!("crossref:book:{}", canonical_title_for_match(title_q)));
            match (do_ol, do_cr) {
                (true, true) => {
                    let (out_ol, out_cr) = tokio::join!(
                        call_search_book(
                            backend,
                            "open_library",
                            entry_id,
                            title_q,
                            first_author_family.as_deref(),
                            "TITLE_PATH",
                            use_cache,
                        ),
                        call_search_book(
                            backend,
                            "crossref",
                            entry_id,
                            title_q,
                            first_author_family.as_deref(),
                            "TITLE_PATH",
                            use_cache,
                        )
                    );
                    col.record("R2_TITLE", 1, out_ol, !r2_executed);
                    r2_executed = true;
                    col.record("R2_TITLE", 1, out_cr, !r2_executed);
                }
                (true, false) => {
                    let out = call_search_book(
                        backend,
                        "open_library",
                        entry_id,
                        title_q,
                        first_author_family.as_deref(),
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
                (false, true) => {
                    let out = call_search_book(
                        backend,
                        "crossref",
                        entry_id,
                        title_q,
                        first_author_family.as_deref(),
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
                (false, false) => {}
            }
        } else {
            if is_enabled("acl_local") && !looks_non_cs_journal(norm) {
                let qk = format!("acl_local:title:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "acl_local",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, true);
                    r2_executed = true;
                }
            }

            if is_enabled("dblp") && !looks_non_cs_journal(norm) {
                let qk = format!("dblp:title:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "dblp",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, true);
                    r2_executed = true;
                }
            }
        }

        // Run all-discipline Crossref / OpenAlex / Europe PMC whenever no strong valid hit exists yet!
        if !has_strong_valid_title_hit(&col.candidates, title_q, norm) {
            if is_enabled("crossref") {
                let qk = format!("crossref:title:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "crossref",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
            }
            if !has_strong_valid_title_hit(&col.candidates, title_q, norm) && is_enabled("openalex")
            {
                let qk = format!("openalex:title:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "openalex",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
            }
            if !has_strong_valid_title_hit(&col.candidates, title_q, norm)
                && !is_book_like
                && is_enabled("europe_pmc")
            {
                let qk = format!("europe_pmc:title:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "europe_pmc",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, !r2_executed);
                    r2_executed = true;
                }
            }
            if !has_strong_valid_title_hit(&col.candidates, title_q, norm)
                && !is_book_like
                && norm.normalized_fields.get("journal").is_none()
                && norm.normalized_fields.get("booktitle").is_none()
                && is_enabled("open_library")
            {
                let qk = format!("open_library:fallback:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_book(
                        backend,
                        "open_library",
                        entry_id,
                        title_q,
                        first_author_family.as_deref(),
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R2_TITLE", 1, out, false);
                    r2_executed = true;
                }
            }
        }

        if is_enabled("ieee") && looks_like_ieee_entry(norm) {
            let qk = format!("ieee:title:{}", canonical_title_for_match(title_q));
            if seen_queries.insert(qk) {
                let out =
                    call_search_title(backend, "ieee", entry_id, title_q, "TITLE_PATH", use_cache)
                        .await;
                col.record("R2_TITLE", 1, out, false);
            }
        }

        if !r2_executed && user_title.is_some() {
            col.record(
                "R2_TITLE",
                1,
                ProviderCallOutcome::skipped(
                    "title_search",
                    "search_title",
                    title_q,
                    ProviderAttemptStatus::SkippedByUser,
                    "SKIPPED_BY_USER: All title search sources disabled or local-only mode",
                ),
                true,
            );
        }

        // =========================================================================
        // R3: Expanded Recall (Subtitle-stripped + First Author; Semantic Scholar fallback)
        // =========================================================================
        let needs_expansion = !has_strong_valid_title_hit(&col.candidates, title_q, norm)
            || has_id_vs_title_disagreement(&col.candidates);
        if needs_expansion {
            let short_title = title_q
                .split(':')
                .next()
                .unwrap_or(title_q)
                .trim()
                .to_string();
            let first_author = norm
                .authors
                .first()
                .filter(|a| !a.is_others)
                .map(|a| a.family.clone())
                .unwrap_or_default();
            let combo_q = if !first_author.is_empty() && short_title.len() >= 6 {
                format!("{} {}", short_title, first_author)
            } else {
                short_title
            };

            if !combo_q.is_empty()
                && canonical_title_for_match(&combo_q) != canonical_title_for_match(title_q)
            {
                if is_enabled("dblp") && !looks_non_cs_journal(norm) && !is_book_like {
                    let qk = format!("dblp:expand:{}", canonical_title_for_match(&combo_q));
                    if seen_queries.insert(qk) {
                        let out = call_search_title(
                            backend,
                            "dblp",
                            entry_id,
                            &combo_q,
                            "TITLE_PATH",
                            use_cache,
                        )
                        .await;
                        col.record("R3_EXPAND", 1, out, false);
                    }
                }
                // Cross-discipline `Title + FirstAuthor` fallback on Crossref & OpenAlex
                // (recovers foundational classics like Planck 1917 when pure-title top-5 were modern 2025 commentaries!)
                if !has_strong_valid_title_hit(&col.candidates, title_q, norm) && is_enabled("crossref") {
                    let qk = format!("crossref:expand:{}", canonical_title_for_match(&combo_q));
                    if seen_queries.insert(qk) {
                        let out = call_search_title(
                            backend,
                            "crossref",
                            entry_id,
                            &combo_q,
                            "TITLE_PATH",
                            use_cache,
                        )
                        .await;
                        col.record("R3_EXPAND", 1, out, false);
                    }
                }
                if !has_strong_valid_title_hit(&col.candidates, title_q, norm) && is_enabled("openalex") {
                    let qk = format!("openalex:expand:{}", canonical_title_for_match(&combo_q));
                    if seen_queries.insert(qk) {
                        let out = call_search_title(
                            backend,
                            "openalex",
                            entry_id,
                            &combo_q,
                            "TITLE_PATH",
                            use_cache,
                        )
                        .await;
                        col.record("R3_EXPAND", 1, out, false);
                    }
                }
            }

            // Bibliographic Coordinate Reverse Lookup (`Author + Year + Volume/FirstPage`):
            // Recovers ANY foreign-language journal paper cited via English translated title (e.g. Einstein 1906 Ann. Phys. 19, 371-381)!
            if norm.resource_category == ResourceCategory::JournalPaper && is_enabled("crossref") {
                let user_year = norm
                    .normalized_fields
                    .get("year")
                    .and_then(|y| y.parse::<i32>().ok());
                let vol_opt = norm
                    .normalized_fields
                    .get("volume")
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                let pages_opt = norm
                    .normalized_fields
                    .get("pages")
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                if let (true, Some(iy)) = (
                    !first_author.is_empty() && (vol_opt.is_some() || pages_opt.is_some()),
                    user_year,
                ) {
                    let has_same_year_author_cand = col.candidates.iter().any(|c| {
                        let y_ok = c
                            .year
                            .map(|cy| (cy - iy).abs() <= 1)
                            .unwrap_or(false)
                            || c.alt_years.iter().any(|&ay| (ay - iy).abs() <= 1);
                        let a_ok = !norm.authors.is_empty()
                            && !c.authors.is_empty()
                            && author_sequence_f1(&norm.authors, &c.authors) >= 0.55;
                        y_ok && a_ok
                    });
                    if !has_same_year_author_cand {
                        let qk = format!(
                            "crossref:coords:{}:{}:{}:{}",
                            first_author.to_ascii_lowercase(),
                            iy,
                            vol_opt.unwrap_or("-"),
                            pages_opt.unwrap_or("-")
                        );
                        if seen_queries.insert(qk) {
                            let out = call_search_biblio_coords(
                                backend,
                                entry_id,
                                &first_author,
                                iy,
                                vol_opt,
                                pages_opt,
                                "TITLE_PATH",
                                use_cache,
                            )
                            .await;
                            col.record("R3_EXPAND", 2, out, false);
                        }
                    }
                }
            }

            let still_ambiguous_or_empty =
                !has_strong_valid_title_hit(&col.candidates, title_q, norm)
                    || has_id_vs_title_disagreement(&col.candidates);
            if still_ambiguous_or_empty && is_enabled("crossref") && !is_book_like {
                // Full Bibliographic Joint Citation Search (`title + first_author + venue + year`)
                // rescues articles whose short/common title was pushed out of pure-title top-10!
                let mut bib_parts = vec![title_q.as_str()];
                if !first_author.is_empty() {
                    bib_parts.push(first_author.as_str());
                }
                if let Some(vn) = norm
                    .normalized_fields
                    .get("journal")
                    .or_else(|| norm.normalized_fields.get("booktitle"))
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                {
                    bib_parts.push(vn);
                }
                if let Some(yr) = norm
                    .normalized_fields
                    .get("year")
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                {
                    bib_parts.push(yr);
                }
                if bib_parts.len() >= 3 {
                    let full_bib_q = bib_parts.join(" ");
                    let qk = format!("crossref:bibjoint:{}", canonical_title_for_match(&full_bib_q));
                    if seen_queries.insert(qk) {
                        let out = call_search_title(
                            backend,
                            "crossref",
                            entry_id,
                            &full_bib_q,
                            "TITLE_PATH",
                            use_cache,
                        )
                        .await;
                        col.record("R3_EXPAND", 2, out, false);
                    }
                }
            }
            let still_no_hit_for_arxiv = !has_strong_valid_title_hit(&col.candidates, title_q, norm);
            if still_no_hit_for_arxiv && !is_book_like && is_enabled("arxiv") {
                let qk = format!("arxiv:expand:{}", canonical_title_for_match(title_q));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "arxiv",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R3_EXPAND", 2, out, false);
                }
            }
            let still_ambiguous_or_empty =
                !has_strong_valid_title_hit(&col.candidates, title_q, norm)
                    || has_id_vs_title_disagreement(&col.candidates);
            if still_ambiguous_or_empty && is_enabled("semantic_scholar") {
                let qk = format!(
                    "semantic_scholar:expand:{}",
                    canonical_title_for_match(title_q)
                );
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "semantic_scholar",
                        entry_id,
                        title_q,
                        "TITLE_PATH",
                        use_cache,
                    )
                    .await;
                    col.record("R3_EXPAND", 2, out, false);
                }
            }
        }
    }

    // =========================================================================
    // R4: Mandatory Formal Version Chase (NEVER short-circuited by arXiv hit! Sec 5.1)
    // =========================================================================
    let is_preprint_or_mixed = norm.resource_category == ResourceCategory::Preprint
        || norm.extracted_ids.arxiv_id.is_some()
        || norm.extracted_ids.openreview_id.is_some()
        || col
            .candidates
            .iter()
            .any(|c| c.version_type == "PREPRINT");

    let mut version_search_status = "NOT_APPLICABLE".to_string();

    if is_preprint_or_mixed {
        if let Some(chase_title) = &effective_title {
            let mut r4_sources_tried = 0usize;
            let mut r4_sources_failed_or_skipped = 0usize;

            let discovered_formal_dois: Vec<String> = col
                .evidence
                .iter()
                .filter_map(|ev| {
                    ev.observed_fields
                        .get("related_formal_doi")
                        .or_else(|| ev.observed_fields.get("related_doi"))
                        .cloned()
                })
                .collect();

            for rdoi in discovered_formal_dois {
                if !rdoi.starts_with("10.48550/") && is_enabled("crossref") {
                    let qk = format!("crossref:id:{}", rdoi);
                    if seen_queries.insert(qk) {
                        let out =
                            call_lookup_id(backend, "crossref", entry_id, &rdoi, None, use_cache)
                                .await;
                        col.record("R4_VERSION", 1, out, true);
                        r4_sources_tried += 1;
                    }
                }
            }

            if is_enabled("acl_local") {
                r4_sources_tried += 1;
                let qk = format!("acl_local:title:{}", canonical_title_for_match(chase_title));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "acl_local",
                        entry_id,
                        chase_title,
                        "VERSION_CHASE",
                        use_cache,
                    )
                    .await;
                    col.record("R4_VERSION", 1, out, true);
                }
            } else {
                r4_sources_failed_or_skipped += 1;
            }

            if is_enabled("dblp") {
                r4_sources_tried += 1;
                let qk = format!("dblp:title:{}", canonical_title_for_match(chase_title));
                if seen_queries.insert(qk) {
                    let out = call_search_title(
                        backend,
                        "dblp",
                        entry_id,
                        chase_title,
                        "VERSION_CHASE",
                        use_cache,
                    )
                    .await;
                    if !matches!(
                        out.status,
                        ProviderAttemptStatus::Ok | ProviderAttemptStatus::NoMatch
                    ) {
                        r4_sources_failed_or_skipped += 1;
                    }
                    col.record("R4_VERSION", 1, out, true);
                }
            } else {
                r4_sources_failed_or_skipped += 1;
            }

            let has_formal_candidate = col
                .candidates
                .iter()
                .any(|c| c.version_type != "PREPRINT" && c.version_type != "UNKNOWN");
            if !has_formal_candidate {
                if is_enabled("crossref") {
                    r4_sources_tried += 1;
                    let qk = format!("crossref:r4:{}", canonical_title_for_match(chase_title));
                    if seen_queries.insert(qk) {
                        let out = call_search_title(
                            backend,
                            "crossref",
                            entry_id,
                            chase_title,
                            "VERSION_CHASE",
                            use_cache,
                        )
                        .await;
                        if !matches!(
                            out.status,
                            ProviderAttemptStatus::Ok | ProviderAttemptStatus::NoMatch
                        ) {
                            r4_sources_failed_or_skipped += 1;
                        }
                        col.record("R4_VERSION", 1, out, true);
                    }
                } else {
                    r4_sources_failed_or_skipped += 1;
                }
            }

            let found_formal_now = col
                .candidates
                .iter()
                .any(|c| c.version_type != "PREPRINT" && c.version_type != "UNKNOWN");
            // Equivalent formal source substitution (Sec 4.1): if at least one broad formal source
            // (`dblp` or `crossref`) completed (`Ok`/`NoMatch`), R4 is complete even if another source was disabled/failed!
            let any_broad_r4_completed = col.attempts.iter().any(|a| {
                a.stage == "R4_VERSION"
                    && matches!(a.provider.as_str(), "dblp" | "crossref")
                    && matches!(
                        a.status,
                        ProviderAttemptStatus::Ok | ProviderAttemptStatus::NoMatch
                    )
            });
            version_search_status = if found_formal_now {
                "FOUND".to_string()
            } else if any_broad_r4_completed {
                "NOT_FOUND".to_string()
            } else if r4_sources_tried == 0 || r4_sources_failed_or_skipped > 0 {
                "INCOMPLETE".to_string()
            } else {
                "NOT_FOUND".to_string()
            };
        } else {
            version_search_status = "INCOMPLETE".to_string();
        }
    }

    // Group-level coverage evaluation (Sec 4.1: "完成同类等效查询可替代失败来源，但保留原失败日志"):
    // Evaluate required logical groups: R1 (if IDs supplied), R2 (if title supplied), R4 (if preprint/mixed).
    let has_input_id = !all_dois.is_empty()
        || norm.extracted_ids.acl_id.is_some()
        || norm.extracted_ids.arxiv_id.is_some()
        || norm.extracted_ids.isbn.is_some();
    let has_input_title = user_title.is_some();

    let mut req_groups = 0usize;
    let mut ok_groups = 0usize;
    let mut tech_failed_groups = 0usize;

    if has_input_id {
        req_groups += 1;
        let r1_ok = col.attempts.iter().any(|a| {
            a.stage == "R1_ID"
                && matches!(
                    a.status,
                    ProviderAttemptStatus::Ok | ProviderAttemptStatus::NoMatch
                )
        });
        let r1_fail = col.attempts.iter().any(|a| {
            a.stage == "R1_ID"
                && matches!(
                    a.status,
                    ProviderAttemptStatus::Timeout
                        | ProviderAttemptStatus::RateLimited
                        | ProviderAttemptStatus::InvalidResponse
                        | ProviderAttemptStatus::AccessDenied
                )
        });
        if r1_ok {
            ok_groups += 1;
        } else if r1_fail {
            tech_failed_groups += 1;
        }
    }

    if has_input_title {
        req_groups += 1;
        // R2 is satisfied if ANY independent title provider (`dblp`, `crossref`, `openalex`, `ieee`, or `acl_local` hit) completed!
        let r2_ok = col.attempts.iter().any(|a| {
            a.stage == "R2_TITLE"
                && ((a.provider != "acl_local"
                    && matches!(
                        a.status,
                        ProviderAttemptStatus::Ok | ProviderAttemptStatus::NoMatch
                    ))
                    || (a.provider == "acl_local" && a.status == ProviderAttemptStatus::Ok))
        });
        let r2_fail = col.attempts.iter().any(|a| {
            a.stage == "R2_TITLE"
                && matches!(
                    a.status,
                    ProviderAttemptStatus::Timeout
                        | ProviderAttemptStatus::RateLimited
                        | ProviderAttemptStatus::InvalidResponse
                        | ProviderAttemptStatus::AccessDenied
                )
        });
        if r2_ok {
            ok_groups += 1;
        } else if r2_fail {
            tech_failed_groups += 1;
        }
    }

    if is_preprint_or_mixed {
        req_groups += 1;
        if version_search_status == "FOUND" || version_search_status == "NOT_FOUND" {
            ok_groups += 1;
        } else {
            let r4_fail = col.attempts.iter().any(|a| {
                a.stage == "R4_VERSION"
                    && matches!(
                        a.status,
                        ProviderAttemptStatus::Timeout
                            | ProviderAttemptStatus::RateLimited
                            | ProviderAttemptStatus::InvalidResponse
                            | ProviderAttemptStatus::AccessDenied
                    )
            });
            if r4_fail {
                tech_failed_groups += 1;
            }
        }
    }

    let coverage = if req_groups == 0 {
        CoverageStatus::NotApplicable
    } else if ok_groups == 0 && tech_failed_groups > 0 {
        CoverageStatus::Failed
    } else if ok_groups == req_groups {
        CoverageStatus::Complete
    } else if ok_groups > 0 {
        CoverageStatus::Partial
    } else {
        CoverageStatus::NotApplicable
    };

    EntryRetrievalBundle {
        candidates: col.candidates,
        evidence: col.evidence,
        attempts: col.attempts,
        coverage,
        version_search_status,
        recovered_title_from_id,
        skipped_required_reasons: col.skipped_required_reasons,
    }
}

fn has_strong_valid_title_hit(
    candidates: &[CandidateVersion],
    query_title: &str,
    norm: &NormalizedEntryData,
) -> bool {
    let user_authors = if !norm.authors.is_empty() {
        &norm.authors
    } else {
        &norm.editors
    };
    let user_year = norm
        .normalized_fields
        .get("year")
        .and_then(|y| y.parse::<i32>().ok());
    let is_book_cat = matches!(
        norm.resource_category,
        ResourceCategory::Book | ResourceCategory::BookChapter
    );
    candidates.iter().any(|c| {
        if c.match_track != "TITLE_PATH" {
            return false;
        }
        if c.version_type == "BOOK_REVIEW" {
            return false;
        }
        if norm.resource_category == ResourceCategory::Book
            && matches!(
                c.version_type.as_str(),
                "JOURNAL_FORMAL" | "CONFERENCE_FORMAL" | "WORKSHOP"
            )
        {
            return false;
        }
        let t_sim = title_similarity(query_title, &c.title);
        if t_sim < 0.88 || !crate::normalize::title_numbers_compatible(&c.title, query_title) {
            return false;
        }
        if !user_authors.is_empty() {
            let cand_authors = if !c.authors.is_empty() {
                &c.authors
            } else {
                &c.editors
            };
            if cand_authors.is_empty() || author_sequence_f1(user_authors, cand_authors) < 0.55 {
                return false;
            }
        }
        // For non-book papers, do not treat a modern commentary/reprint decades apart (e.g. 2025 commentary on 1917 paper,
        // or 1915 repository record for 1906 paper) as a strong hit that short-circuits R2/R3!
        if !is_book_cat && c.version_type != "BOOK_FORMAL" {
            if let (Some(iy), Some(cy)) = (user_year, c.year) {
                let in_alt = c.alt_years.iter().any(|&ay| (ay - iy).abs() <= 2);
                if (cy - iy).abs() > 2 && !in_alt {
                    return false;
                }
            }
        }
        true
    })
}

fn looks_biomed_or_neuro_entry(norm: &NormalizedEntryData) -> bool {
    if let Some(j) = norm.normalized_fields.get("journal") {
        let jl = j.to_ascii_lowercase();
        return jl.contains("neuro")
            || jl.contains("biobehav")
            || jl.contains("psych")
            || jl.contains("med")
            || jl.contains("clin")
            || jl.contains("biol")
            || jl.contains("brain")
            || jl.contains("cell")
            || jl.contains("lancet")
            || jl.contains("jama")
            || jl.contains("bmj")
            || jl.contains("plos")
            || jl.contains("physiological")
            || jl.contains("pharmacol");
    }
    false
}

fn looks_non_cs_journal(norm: &NormalizedEntryData) -> bool {
    if norm.resource_category != ResourceCategory::JournalPaper {
        return false;
    }
    let Some(j) = norm.normalized_fields.get("journal") else {
        return false;
    };
    let jl = j.to_ascii_lowercase();
    if jl.contains("comput")
        || jl.contains("inform")
        || jl.contains("software")
        || jl.contains("ieee")
        || jl.contains("acm")
        || jl.contains("artificial")
        || jl.contains("machine learning")
        || jl.contains("pattern")
        || jl.contains("cyber")
        || jl.contains("data")
        || jl.contains("linguist")
        || jl.contains("corr")
        || jl.contains("arxiv")
    {
        return false;
    }
    looks_biomed_or_neuro_entry(norm)
        || jl.contains("physical review")
        || jl.contains("phys. rev")
        || jl.contains("chemical")
        || jl.contains("sociolog")
        || jl.contains("econom")
}

fn looks_like_ieee_entry(norm: &NormalizedEntryData) -> bool {
    for k in &["booktitle", "journal", "publisher"] {
        if let Some(v) = norm.normalized_fields.get(*k) {
            let vl = v.to_ascii_lowercase();
            if vl.contains("ieee")
                || vl.contains("cvpr")
                || vl.contains("iccv")
                || vl.contains("computer vision and pattern recognition")
                || vl.contains("transactions on")
            {
                return true;
            }
        }
    }
    false
}

fn has_id_vs_title_disagreement(candidates: &[CandidateVersion]) -> bool {
    let id_cands: Vec<&CandidateVersion> = candidates
        .iter()
        .filter(|c| c.match_track == "ID_PATH")
        .collect();
    let title_cands: Vec<&CandidateVersion> = candidates
        .iter()
        .filter(|c| c.match_track == "TITLE_PATH")
        .collect();
    if id_cands.is_empty() || title_cands.is_empty() {
        return false;
    }
    for ic in &id_cands {
        for tc in &title_cands {
            if ic.normalized_title == tc.normalized_title {
                return false;
            }
        }
    }
    true
}

async fn call_lookup_id(
    backend: &RetrievalBackend,
    provider: &str,
    entry_id: &str,
    id: &str,
    arxiv_ver: Option<&str>,
    use_cache: bool,
) -> ProviderCallOutcome {
    match backend {
        RetrievalBackend::Live { online, acl } => match provider {
            "acl_local" => acl.lookup_id(entry_id, id),
            "crossref" => online.crossref_lookup_doi(entry_id, id, use_cache).await,
            "doi_org" => online.doi_org_lookup_csl(entry_id, id, use_cache).await,
            "datacite" => online.datacite_lookup_doi(entry_id, id, use_cache).await,
            "arxiv" => online.arxiv_lookup_id(entry_id, id, arxiv_ver, use_cache).await,
            "openalex" => online.openalex_search(entry_id, id, true, "ID_PATH", use_cache).await,
            "europe_pmc" => online.europe_pmc_search(entry_id, id, true, "ID_PATH", use_cache).await,
            "open_library" => online.open_library_lookup_isbn(entry_id, id, use_cache).await,
            "ieee" => online.ieee_search(entry_id, id, true, "ID_PATH", use_cache).await,
            _ => ProviderCallOutcome::skipped(
                provider,
                "lookup_id",
                id,
                ProviderAttemptStatus::Unsupported,
                "Unsupported ID lookup provider",
            ),
        },
        RetrievalBackend::Mock { transport, acl } => {
            if provider == "acl_local" {
                if let Some(acl_idx) = acl {
                    let res = acl_idx.lookup_id(entry_id, id);
                    if res.status == ProviderAttemptStatus::Ok {
                        return res;
                    }
                }
            }
            let key = match arxiv_ver {
                Some(v) => format!("{}{}", id, v),
                None => id.to_string(),
            };
            transport.call(provider, "lookup_id", &key)
        }
    }
}

async fn call_search_title(
    backend: &RetrievalBackend,
    provider: &str,
    entry_id: &str,
    query: &str,
    match_track: &str,
    use_cache: bool,
) -> ProviderCallOutcome {
    match backend {
        RetrievalBackend::Live { online, acl } => match provider {
            "acl_local" => acl.search_title(entry_id, query, match_track),
            "dblp" => online.dblp_search(entry_id, query, match_track, use_cache).await,
            "crossref" => {
                online
                    .crossref_search_title(entry_id, query, match_track, use_cache)
                    .await
            }
            "arxiv" => {
                online
                    .arxiv_search_title(entry_id, query, match_track, use_cache)
                    .await
            }
            "openalex" => {
                online
                    .openalex_search(entry_id, query, false, match_track, use_cache)
                    .await
            }
            "europe_pmc" => {
                online
                    .europe_pmc_search(entry_id, query, false, match_track, use_cache)
                    .await
            }
            "open_library" => {
                online
                    .open_library_search_book(entry_id, query, None, match_track, use_cache)
                    .await
            }
            "semantic_scholar" => {
                online
                    .semantic_scholar_search(entry_id, query, match_track, use_cache)
                    .await
            }
            "ieee" => {
                online
                    .ieee_search(entry_id, query, false, match_track, use_cache)
                    .await
            }
            _ => ProviderCallOutcome::skipped(
                provider,
                "search_title",
                query,
                ProviderAttemptStatus::Unsupported,
                "Unsupported title search provider",
            ),
        },
        RetrievalBackend::Mock { transport, acl } => {
            if provider == "acl_local" {
                if let Some(acl_idx) = acl {
                    let res = acl_idx.search_title(entry_id, query, match_track);
                    if res.status == ProviderAttemptStatus::Ok {
                        return res;
                    }
                }
            }
            transport.call(provider, "search_title", query)
        }
    }
}

async fn call_search_book(
    backend: &RetrievalBackend,
    provider: &str,
    entry_id: &str,
    title_query: &str,
    author_hint: Option<&str>,
    match_track: &str,
    use_cache: bool,
) -> ProviderCallOutcome {
    match backend {
        RetrievalBackend::Live { online, .. } => match provider {
            "open_library" => {
                online
                    .open_library_search_book(entry_id, title_query, author_hint, match_track, use_cache)
                    .await
            }
            "crossref" => {
                online
                    .crossref_search_book(entry_id, title_query, author_hint, match_track, use_cache)
                    .await
            }
            _ => call_search_title(backend, provider, entry_id, title_query, match_track, use_cache).await,
        },
        RetrievalBackend::Mock { transport, .. } => {
            transport.call(provider, "search_title", title_query)
        }
    }
}

async fn call_search_book_chapter(
    backend: &RetrievalBackend,
    entry_id: &str,
    chapter_title: &str,
    booktitle_opt: Option<&str>,
    author_hint: Option<&str>,
    match_track: &str,
    use_cache: bool,
) -> ProviderCallOutcome {
    match backend {
        RetrievalBackend::Live { online, .. } => {
            online
                .crossref_search_book_chapter(
                    entry_id,
                    chapter_title,
                    booktitle_opt,
                    author_hint,
                    match_track,
                    use_cache,
                )
                .await
        }
        RetrievalBackend::Mock { transport, .. } => {
            transport.call("crossref", "search_title", chapter_title)
        }
    }
}

async fn call_search_biblio_coords(
    backend: &RetrievalBackend,
    entry_id: &str,
    author_family: &str,
    year: i32,
    volume_opt: Option<&str>,
    pages_opt: Option<&str>,
    match_track: &str,
    use_cache: bool,
) -> ProviderCallOutcome {
    match backend {
        RetrievalBackend::Live { online, .. } => {
            online
                .crossref_search_by_biblio_coords(
                    entry_id,
                    author_family,
                    year,
                    volume_opt,
                    pages_opt,
                    match_track,
                    use_cache,
                )
                .await
        }
        RetrievalBackend::Mock { transport, .. } => {
            let key = format!("{}:{}:{}", author_family, year, pages_opt.unwrap_or("-"));
            transport.call("crossref", "search_coords", &key)
        }
    }
}
