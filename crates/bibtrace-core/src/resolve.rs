use crate::models::{
    CandidateVersion, ConflictAlternative, ConflictRecord, ConflictState,
    DuplicateGroupKind, DuplicateGroupView, DuplicateMemberView, EntryVerificationResult,
    EvidenceRecord, ExistenceStatus, ProviderAttemptStatus, ResourceCategory, ReviewState,
    SourceRole, VersionLinkRecord,
};
use crate::normalize::{
    author_sequence_f1, has_unmatched_paratext_subtitle, is_pod_or_facsimile_reprint_publisher,
    isbns_equivalent, strip_book_series_descriptors, title_numbers_compatible, title_similarity,
    NormalizedEntryData,
};
use crate::providers::extract_arxiv_from_doi;
use crate::retrieve::EntryRetrievalBundle;
use chrono::Utc;
use std::collections::{BTreeMap, BTreeSet};

pub const AMBIGUITY_SCORE_GAP_THRESHOLD: f64 = 0.05;

pub struct ResolutionOutput {
    pub existence: ExistenceStatus,
    pub versions: Vec<CandidateVersion>,
    pub version_links: Vec<VersionLinkRecord>,
    pub cited_version_id: Option<String>,
    pub formal_version_id: Option<String>,
    pub latest_version_id: Option<String>,
    pub preferred_version_id: Option<String>,
    pub version_search_status: String,
    pub pre_conflicts: Vec<ConflictRecord>,
    pub disputed_source_fields: BTreeMap<String, Vec<(String, String, SourceRole)>>, // field -> [(val, ev_id, role)]
    pub must_disambiguate: bool,
    pub reason_codes: Vec<String>,
}

/// Merges multi-source candidates, scores them with missing-field denominator renormalization,
/// preserves dual-track (`ID_PATH` vs `TITLE_PATH`) candidates so wrong DOIs never crush title matches (A05),
/// enforces number/ambiguity guards (A09), and constructs the 5-pointer version graph (Sec 4.2 & 5).
pub fn resolve_entity_and_versions(
    entry_id: &str,
    norm: &NormalizedEntryData,
    bundle: &EntryRetrievalBundle,
) -> ResolutionOutput {
    let mut reason_codes = Vec::new();
    let mut pre_conflicts = Vec::new();
    let mut version_links = Vec::new();

    let user_title = norm
        .normalized_fields
        .get("title")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_any_strong_id = norm.extracted_ids.doi.is_some()
        || norm.extracted_ids.arxiv_id.is_some()
        || norm.extracted_ids.acl_id.is_some()
        || norm.extracted_ids.openreview_id.is_some();

    // Insufficient input guard: only author/year without title or strong ID (Sec 4.1)
    if user_title.is_none() && !has_any_strong_id {
        reason_codes.push("INSUFFICIENT_INPUT_NO_TITLE_OR_ID".to_string());
        return ResolutionOutput {
            existence: ExistenceStatus::InsufficientInput,
            versions: bundle.candidates.clone(),
            version_links,
            cited_version_id: None,
            formal_version_id: None,
            latest_version_id: None,
            preferred_version_id: None,
            version_search_status: bundle.version_search_status.clone(),
            pre_conflicts,
            disputed_source_fields: BTreeMap::new(),
            must_disambiguate: false,
            reason_codes,
        };
    }

    // Check if zero effective queries ran (e.g. local-only mode with no local hit) vs all failed technically
    let any_effective_attempt = bundle.attempts.iter().any(|a| {
        matches!(
            a.status,
            ProviderAttemptStatus::Ok | ProviderAttemptStatus::NoMatch
        )
    });
    let any_tech_failure = bundle.attempts.iter().any(|a| {
        matches!(
            a.status,
            ProviderAttemptStatus::Timeout
                | ProviderAttemptStatus::RateLimited
                | ProviderAttemptStatus::InvalidResponse
                | ProviderAttemptStatus::AccessDenied
        )
    });

    if bundle.candidates.is_empty() {
        let existence = if !any_effective_attempt && any_tech_failure {
            reason_codes.push("ALL_REQUIRED_QUERIES_FAILED".to_string());
            ExistenceStatus::CheckFailed
        } else if !any_effective_attempt {
            reason_codes.push("NO_ACTIVE_SOURCES_CHECKED".to_string());
            ExistenceStatus::NotChecked
        } else {
            reason_codes.push("NO_MATCH_IN_CHECKED_SOURCES".to_string());
            ExistenceStatus::NotFound
        };
        return ResolutionOutput {
            existence,
            versions: Vec::new(),
            version_links,
            cited_version_id: None,
            formal_version_id: None,
            latest_version_id: None,
            preferred_version_id: None,
            version_search_status: bundle.version_search_status.clone(),
            pre_conflicts,
            disputed_source_fields: BTreeMap::new(),
            must_disambiguate: false,
            reason_codes,
        };
    }

    // 1. Merge identical versions across sources (same canonical DOI/ACL/arXiv version without identity conflict)
    // while tracking intra-version field disagreements across sources (for Sec 8.3 / A06!).
    let (mut merged_versions, disputed_by_version) =
        merge_compatible_candidates(&bundle.candidates, &bundle.evidence);

    // 2. Score every merged candidate against user input (renormalizing weights for missing fields, Sec 4.2)
    for cand in &mut merged_versions {
        cand.score = score_candidate_against_input(cand, norm, user_title.as_deref());
    }
    merged_versions.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // 3. Dual-track separation: check ID_PATH best vs TITLE_PATH best for IDENTIFIER_MISMATCH (Sec 4.2, Sec 8.2 / A05)
    let id_match_cand = find_input_id_target(&merged_versions, norm);
    let best_title_cand = if let Some(ut) = &user_title {
        merged_versions
            .iter()
            .filter(|c| {
                let t_sim = title_similarity(ut, &c.title);
                let nums_ok = title_numbers_compatible(ut, &c.title);
                let auth_ok = norm.authors.is_empty()
                    || c.authors.is_empty()
                    || author_sequence_f1(&norm.authors, &c.authors) >= 0.75;
                t_sim >= 0.90 && nums_ok && auth_ok
            })
            .max_by(|a, b| {
                a.score
                    .partial_cmp(&b.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .cloned()
    } else {
        None
    };

    // Case: Input gave a DOI/ID that points to Paper B, while Title + Authors strongly match Paper A (A05 MultiWOZ!)
    if let (Some(id_cand), Some(title_cand), Some(ut)) =
        (&id_match_cand, &best_title_cand, &user_title)
    {
        let id_title_sim = title_similarity(ut, &id_cand.title);
        if id_cand.version_id != title_cand.version_id && id_title_sim < 0.75 {
            reason_codes.push("IDENTIFIER_MISMATCH_TITLE_CONFIRMED".to_string());
            let wrong_doi = norm
                .extracted_ids
                .doi
                .clone()
                .unwrap_or_else(|| id_cand.version_id.clone());
            let correct_doi_or_id = title_cand
                .doi
                .clone()
                .unwrap_or_else(|| title_cand.version_id.clone());

            pre_conflicts.push(ConflictRecord {
                conflict_id: format!("c:{}:id_mismatch", entry_id),
                conflict_type: "IDENTIFIER_MISMATCH".to_string(),
                field: "doi".to_string(),
                alternatives: vec![
                    ConflictAlternative {
                        value: format!("{} ({})", wrong_doi, id_cand.title),
                        version_id: Some(id_cand.version_id.clone()),
                        evidence_id: id_cand.evidence_ids.first().cloned().unwrap_or_default(),
                        label: Some("输入 DOI 实际指向的另一篇论文 / Target of input DOI".to_string()),
                    },
                    ConflictAlternative {
                        value: format!("{} ({})", correct_doi_or_id, title_cand.title),
                        version_id: Some(title_cand.version_id.clone()),
                        evidence_id: title_cand.evidence_ids.first().cloned().unwrap_or_default(),
                        label: Some("题名与作者匹配的真实文献 / Matched work by title & authors".to_string()),
                    },
                ],
                state: ConflictState::Open,
                selected_value: None,
                rule_id: "ID_MISMATCH_01".to_string(),
                reason: format!(
                    "题名与作者强匹配《{}》，但输入的标识符 `{}` 实际指向另一篇文献《{}》。已保留双方证据链接。",
                    title_cand.title, wrong_doi, id_cand.title
                ),
                created_at: Utc::now().to_rfc3339(),
            });

            let disputed_fields = disputed_by_version
                .get(&title_cand.version_id)
                .cloned()
                .unwrap_or_default();
            emit_intra_version_disputes(entry_id, &title_cand.version_id, &disputed_fields, &mut pre_conflicts);

            return ResolutionOutput {
                existence: if has_authoritative_role(title_cand, &bundle.evidence) {
                    ExistenceStatus::Confirmed
                } else {
                    ExistenceStatus::IndexOnly
                },
                versions: merged_versions,
                version_links,
                cited_version_id: Some(title_cand.version_id.clone()),
                formal_version_id: if title_cand.version_type != "PREPRINT" {
                    Some(title_cand.version_id.clone())
                } else {
                    None
                },
                latest_version_id: Some(title_cand.version_id.clone()),
                preferred_version_id: Some(title_cand.version_id.clone()),
                version_search_status: bundle.version_search_status.clone(),
                pre_conflicts,
                disputed_source_fields: disputed_fields,
                must_disambiguate: false,
                reason_codes,
            };
        }
    }

    // Case: Input ID points to B, and no strong title match A exists, yet input title conflicts with B -> Ambiguous!
    if let (Some(id_cand), None, Some(ut)) = (&id_match_cand, &best_title_cand, &user_title) {
        let id_title_sim = title_similarity(ut, &id_cand.title);
        if id_title_sim < 0.75 {
            reason_codes.push("IDENTIFIER_AND_TITLE_MUTUALLY_EXCLUSIVE".to_string());
            pre_conflicts.push(ConflictRecord {
                conflict_id: format!("c:{}:id_ambiguous", entry_id),
                conflict_type: "IDENTIFIER_MISMATCH".to_string(),
                field: "identity".to_string(),
                alternatives: merged_versions
                    .iter()
                    .take(3)
                    .map(|c| ConflictAlternative {
                        value: format!("{} ({})", c.title, c.version_id),
                        version_id: Some(c.version_id.clone()),
                        evidence_id: c.evidence_ids.first().cloned().unwrap_or_default(),
                        label: Some(c.label.clone()),
                    })
                    .collect(),
                state: ConflictState::Open,
                selected_value: None,
                rule_id: "ID_MISMATCH_02".to_string(),
                reason: "输入标识符指向的文献与输入题名严重不符，且题名检索未能唯一锁定目标作品，禁止自动选定。".to_string(),
                created_at: Utc::now().to_rfc3339(),
            });
            return ResolutionOutput {
                existence: ExistenceStatus::Ambiguous,
                versions: merged_versions,
                version_links,
                cited_version_id: None,
                formal_version_id: None,
                latest_version_id: None,
                preferred_version_id: None,
                version_search_status: bundle.version_search_status.clone(),
                pre_conflicts,
                disputed_source_fields: BTreeMap::new(),
                must_disambiguate: true,
                reason_codes,
            };
        }
    }

    // 4. Group same-work versions BEFORE checking top-2 distinct-work ambiguity gap (`< 0.05`, Sec 4.2)!
    let top_cand = &merged_versions[0];
    if let Some(ut) = &user_title {
        let mut top_t_sim = title_similarity(ut, &top_cand.title);
        let mut nums_match = title_numbers_compatible(ut, &top_cand.title);
        // If input is `@incollection` / `@inbook` and top candidate is the parent whole-book (`BOOK_FORMAL`),
        // evaluate similarity against input `booktitle` so parent monograph verification locks cleanly!
        if norm.resource_category == ResourceCategory::BookChapter
            && top_cand.version_type == "BOOK_FORMAL"
        {
            if let Some(bt) = norm.normalized_fields.get("booktitle") {
                let bt_sim = title_similarity(bt, &top_cand.title);
                if bt_sim > top_t_sim {
                    top_t_sim = bt_sim;
                    nums_match = title_numbers_compatible(bt, &top_cand.title);
                }
            }
        }
        let has_id_match_on_top = id_match_cand
            .as_ref()
            .map(|ic| ic.version_id == top_cand.version_id)
            .unwrap_or(false);

        // Sec 4.2 Path B & Book-Review Guard:
        // 1. A `@book` entry must NEVER auto-confirm against a journal book-review (`BOOK_REVIEW` / 2-page `JOURNAL_FORMAL`)!
        // 2. Without an explicit input ID match, an authorless candidate (`top_cand.authors.is_empty()`) cannot satisfy Path B when user provided authors!
        let incompatible_book_vs_review = top_cand.version_type == "BOOK_REVIEW"
            || (norm.resource_category == ResourceCategory::Book
                && matches!(
                    top_cand.version_type.as_str(),
                    "JOURNAL_FORMAL" | "CONFERENCE_FORMAL" | "WORKSHOP"
                )
                && !has_id_match_on_top);
        let eff_user_authors = if !norm.authors.is_empty() {
            &norm.authors
        } else {
            &norm.editors
        };
        let eff_cand_authors = if !top_cand.authors.is_empty() {
            &top_cand.authors
        } else {
            &top_cand.editors
        };
        let unverified_missing_authors = !has_id_match_on_top
            && !eff_user_authors.is_empty()
            && eff_cand_authors.is_empty();

        let auth_f1 = if !eff_user_authors.is_empty() && !eff_cand_authors.is_empty() {
            author_sequence_f1(eff_user_authors, eff_cand_authors)
        } else if unverified_missing_authors {
            0.0
        } else {
            1.0
        };

        // Non-ID Multi-Dimensional Auto-Lock Guard (for non-book papers):
        // Never blindly lock a merely fuzzy title match (`top_t_sim < 0.98`) when no ID matches AND
        // publication year diverges by >= 2 years while venue also conflicts (e.g. 1917 Sitzungsberichte vs 2025 BBAW commentary)!
        // IMPORTANT: Check `norm.resource_category` ONLY — never let a candidate's `BOOK_FORMAL` tag poison an `@article`!
        let is_book_entry_check = matches!(
            norm.resource_category,
            ResourceCategory::Book | ResourceCategory::BookChapter
        );
        let is_paratext_hijack =
            !has_id_match_on_top && has_unmatched_paratext_subtitle(ut, &top_cand.title);
        let is_preprint_pair = norm.resource_category == ResourceCategory::Preprint
            || top_cand.version_type == "PREPRINT";
        let severe_non_id_year_venue_conflict = if !has_id_match_on_top
            && !is_book_entry_check
            && !is_preprint_pair
            && top_t_sim < 0.98
        {
            let iy_opt = norm
                .normalized_fields
                .get("year")
                .and_then(|y| y.parse::<i32>().ok());
            let year_far = match (iy_opt, top_cand.year) {
                (Some(iy), Some(cy)) => {
                    (cy - iy).abs() >= 2
                        && !top_cand.alt_years.iter().any(|&ay| (ay - iy).abs() <= 1)
                }
                _ => false,
            };
            let input_venue = norm
                .normalized_fields
                .get("journal")
                .or_else(|| norm.normalized_fields.get("booktitle"));
            let venue_conflicts = match (input_venue, &top_cand.venue) {
                (Some(iv), Some(cv)) => title_similarity(iv, cv) < 0.45,
                _ => false,
            };
            year_far && venue_conflicts
        } else {
            false
        };

        // Guard A09: Key numbers in title differ (e.g. "2.1" vs "2.2"), same title with different authors, book-review false hit, or multi-dim year/venue conflict!
        if top_t_sim < 0.86
            || !nums_match
            || auth_f1 < 0.50
            || incompatible_book_vs_review
            || is_paratext_hijack
            || severe_non_id_year_venue_conflict
        {
            let existence = if top_t_sim >= 0.65 || severe_non_id_year_venue_conflict {
                reason_codes.push("CANDIDATE_AMBIGUITY_NUMBER_OR_AUTHOR_MISMATCH".to_string());
                pre_conflicts.push(ConflictRecord {
                    conflict_id: format!("c:{}:ambig", entry_id),
                    conflict_type: "CANDIDATE_AMBIGUITY".to_string(),
                    field: "identity".to_string(),
                    alternatives: merged_versions
                        .iter()
                        .take(4)
                        .map(|c| ConflictAlternative {
                            value: format!("{} — {}", c.title, c.label),
                            version_id: Some(c.version_id.clone()),
                            evidence_id: c.evidence_ids.first().cloned().unwrap_or_default(),
                            label: Some(format!("匹配分 {:.3}", c.score)),
                        })
                        .collect(),
                    state: ConflictState::Open,
                    selected_value: None,
                    rule_id: "AMBIGUITY_01".to_string(),
                    reason: if incompatible_book_vs_review {
                        "输入为图书 (@book)，而检索到的候选为期刊发表的同名书评（无原书作者或容器为期刊文章），已拦截错误归并。".to_string()
                    } else if severe_non_id_year_venue_conflict {
                        "候选题名近似但发表年份与期刊/载体均存在显著冲突（疑似不同时期译本、合集或近似文献），已拦截强行锁定。".to_string()
                    } else if unverified_missing_authors {
                        "候选记录缺失作者元数据，无法仅凭题名自动确认为同一作品，保留待人工核实。".to_string()
                    } else if !nums_match {
                        "候选题名接近但关键数字/版本号不同，禁止仅凭最高分自动归并。".to_string()
                    } else if auth_f1 < 0.50 {
                        "候选题名相近但作者序列不匹配（同题异作者），保留歧义待人工确认。".to_string()
                    } else {
                        "仅存在近似候选，证据不足以自动认定为同一作品。".to_string()
                    },
                    created_at: Utc::now().to_rfc3339(),
                });
                ExistenceStatus::Ambiguous
            } else {
                reason_codes.push("LOW_SIMILARITY_NO_VALID_CANDIDATE".to_string());
                ExistenceStatus::NotFound
            };

            return ResolutionOutput {
                existence,
                versions: merged_versions,
                version_links,
                cited_version_id: None,
                formal_version_id: None,
                latest_version_id: None,
                preferred_version_id: None,
                version_search_status: bundle.version_search_status.clone(),
                pre_conflicts,
                disputed_source_fields: BTreeMap::new(),
                must_disambiguate: existence == ExistenceStatus::Ambiguous,
                reason_codes,
            };
        }
    }

    // Separate candidates belonging to the SAME work as `top_cand` vs DIFFERENT works
    let mut same_work_indices = vec![0usize];
    let mut second_distinct_work_score: Option<(usize, f64)> = None;

    for idx in 1..merged_versions.len() {
        let cand = &merged_versions[idx];
        if are_same_work_versions(top_cand, cand, &bundle.evidence) {
            same_work_indices.push(idx);
        } else if second_distinct_work_score.is_none() {
            second_distinct_work_score = Some((idx, cand.score));
        }
    }

    // Check top-2 distinct works ambiguity threshold (< 0.05) when no unique strong ID locks `top_cand`
    let has_unique_id_lock = id_match_cand
        .as_ref()
        .map(|ic| same_work_indices.iter().any(|&i| merged_versions[i].version_id == ic.version_id))
        .unwrap_or(false);

    if !has_unique_id_lock {
        if let Some((rival_idx, rival_score)) = second_distinct_work_score {
            if (top_cand.score - rival_score).abs() < AMBIGUITY_SCORE_GAP_THRESHOLD {
                reason_codes.push("TOP2_SCORE_GAP_BELOW_THRESHOLD".to_string());
                let rival = &merged_versions[rival_idx];
                pre_conflicts.push(ConflictRecord {
                    conflict_id: format!("c:{}:close_tie", entry_id),
                    conflict_type: "CANDIDATE_AMBIGUITY".to_string(),
                    field: "identity".to_string(),
                    alternatives: vec![
                        ConflictAlternative {
                            value: format!("{} ({})", top_cand.title, top_cand.label),
                            version_id: Some(top_cand.version_id.clone()),
                            evidence_id: top_cand.evidence_ids.first().cloned().unwrap_or_default(),
                            label: Some(format!("score={:.3}", top_cand.score)),
                        },
                        ConflictAlternative {
                            value: format!("{} ({})", rival.title, rival.label),
                            version_id: Some(rival.version_id.clone()),
                            evidence_id: rival.evidence_ids.first().cloned().unwrap_or_default(),
                            label: Some(format!("score={:.3}", rival.score)),
                        },
                    ],
                    state: ConflictState::Open,
                    selected_value: None,
                    rule_id: "AMBIGUITY_02".to_string(),
                    reason: format!(
                        "前两名不同作品候选分差 {:.3} < {:.2}，禁止仅凭最高分自动确认。",
                        (top_cand.score - rival_score).abs(),
                        AMBIGUITY_SCORE_GAP_THRESHOLD
                    ),
                    created_at: Utc::now().to_rfc3339(),
                });
                return ResolutionOutput {
                    existence: ExistenceStatus::Ambiguous,
                    versions: merged_versions,
                    version_links,
                    cited_version_id: None,
                    formal_version_id: None,
                    latest_version_id: None,
                    preferred_version_id: None,
                    version_search_status: bundle.version_search_status.clone(),
                    pre_conflicts,
                    disputed_source_fields: BTreeMap::new(),
                    must_disambiguate: true,
                    reason_codes,
                };
            }
        }
    }

    // Assign common `work_id` to all same-work versions, and for `BOOK_FORMAL` share the full
    // Work-Edition `alt_years` & `alt_publishers` timeline across sibling editions!
    let work_id = format!("work:{}", entry_id);
    let mut union_book_years: Vec<i32> = Vec::new();
    let mut union_book_pubs: Vec<String> = Vec::new();
    let any_book_in_work = same_work_indices
        .iter()
        .any(|&i| merged_versions[i].version_type == "BOOK_FORMAL");
    if any_book_in_work {
        for &i in &same_work_indices {
            if let Some(y) = merged_versions[i].year {
                if !union_book_years.contains(&y) {
                    union_book_years.push(y);
                }
            }
            for &ay in &merged_versions[i].alt_years {
                if !union_book_years.contains(&ay) {
                    union_book_years.push(ay);
                }
            }
            if let Some(p) = &merged_versions[i].publisher {
                if !union_book_pubs.iter().any(|ep| ep.eq_ignore_ascii_case(p)) {
                    union_book_pubs.push(p.clone());
                }
            }
            for ap in &merged_versions[i].alt_publishers {
                if !union_book_pubs.iter().any(|ep| ep.eq_ignore_ascii_case(ap)) {
                    union_book_pubs.push(ap.clone());
                }
            }
        }
        union_book_years.sort_unstable();
    }
    for &i in &same_work_indices {
        merged_versions[i].work_id = Some(work_id.clone());
        if merged_versions[i].version_type == "BOOK_FORMAL" {
            for &y in &union_book_years {
                if !merged_versions[i].alt_years.contains(&y) {
                    merged_versions[i].alt_years.push(y);
                }
            }
            merged_versions[i].alt_years.sort_unstable();
            for p in &union_book_pubs {
                if !merged_versions[i]
                    .alt_publishers
                    .iter()
                    .any(|ep| ep.eq_ignore_ascii_case(p))
                {
                    merged_versions[i].alt_publishers.push(p.clone());
                }
            }
        }
    }

    let work_versions: Vec<CandidateVersion> = same_work_indices
        .iter()
        .map(|&i| merged_versions[i].clone())
        .collect();

    // 5. Determine `cited_version_id`, `formal_version_id`, `latest_version_id`, `preferred_version_id` (Sec 5.1 & 5.2)
    let cited_version = select_cited_version(&work_versions, norm);
    let cited_version_id = Some(cited_version.version_id.clone());

    // Formal version: reliable non-preprint publication (`CONFERENCE_FORMAL`, `JOURNAL_FORMAL`, `WORKSHOP`, `BOOK_FORMAL`, `BOOK_CHAPTER_FORMAL`)
    let is_book_entry = matches!(
        norm.resource_category,
        ResourceCategory::Book | ResourceCategory::BookChapter
    ) || cited_version.version_type == "BOOK_FORMAL"
        || cited_version.version_type == "BOOK_CHAPTER_FORMAL";

    let formal_candidates: Vec<&CandidateVersion> = work_versions
        .iter()
        .filter(|v| {
            matches!(
                v.version_type.as_str(),
                "CONFERENCE_FORMAL"
                    | "JOURNAL_FORMAL"
                    | "WORKSHOP"
                    | "BOOK_FORMAL"
                    | "BOOK_CHAPTER_FORMAL"
            )
        })
        .collect();

    let formal_version = if is_book_entry && cited_version.version_type != "PREPRINT" {
        Some(&cited_version)
    } else if formal_candidates.len() == 1 {
        Some(formal_candidates[0])
    } else if formal_candidates.len() > 1 {
        // Prefer the one matching cited version if cited is formal; otherwise check conference vs extended journal
        formal_candidates
            .iter()
            .copied()
            .find(|fc| fc.version_id == cited_version.version_id)
            .or_else(|| {
                // Multiple peer formal versions -> do NOT blindly pick max year; record conflict!
                reason_codes.push("MULTIPLE_FORMAL_VERSIONS_DETECTED".to_string());
                None
            })
    } else {
        None
    };

    let formal_version_id = formal_version.map(|v| v.version_id.clone());

    // Latest public version by verified date/revision sequence (Sec 5.2, A21)
    let latest_version = pick_latest_version(&work_versions, formal_version);
    let latest_version_id = latest_version.map(|v| v.version_id.clone());

    // Preferred version:
    // - If formal version exists and no newer post-formal preprint revision overrides it, recommend formal version.
    // - If a preprint revision (`v3`) is provably newer than the formal publication (A21!), recommend latest or keep formal noted and prompt user!
    let mut newer_preprint_after_formal = false;
    if let (Some(fv), Some(lv)) = (formal_version, latest_version) {
        if lv.version_id != fv.version_id && lv.version_type == "PREPRINT" {
            if let (Some(ly), Some(fy)) = (lv.year, fv.year) {
                if ly > fy {
                    newer_preprint_after_formal = true;
                }
            }
            if let (Some(ld), Some(fd)) = (&lv.date_raw, &fv.date_raw) {
                if ld.len() >= 10 && fd.len() >= 10 && ld > fd {
                    newer_preprint_after_formal = true;
                }
            }
        }
    }

    let preferred_version_id = if newer_preprint_after_formal {
        latest_version_id.clone()
    } else if formal_version_id.is_some() {
        formal_version_id.clone()
    } else if latest_version_id.is_some() {
        latest_version_id.clone()
    } else {
        cited_version_id.clone()
    };

    // Build explicit `VersionLinkRecord`s and version conflicts (Sec 5.3)
    for v in &work_versions {
        if v.version_id != cited_version.version_id {
            let rel = if v.version_type == "PREPRINT" {
                "PREPRINT_OF"
            } else {
                "FORMAL_PUBLICATION"
            };
            version_links.push(VersionLinkRecord {
                link_id: format!("vl:{}:{}:{}", entry_id, cited_version.version_id, v.version_id),
                from_version_id: cited_version.version_id.clone(),
                to_version_id: v.version_id.clone(),
                relation_type: rel.to_string(),
                auto_linked: true,
                reason: "题名及完整作者序列一致，版本身份相容。".to_string(),
                evidence_ids: v.evidence_ids.clone(),
            });
        }
    }

    // Conflict: Preprint cited, formal version confirmed (Section 8.1 BERT / A04!)
    if cited_version.version_type == "PREPRINT" {
        if let Some(fv) = formal_version {
            reason_codes.push("FORMAL_VERSION_FOUND".to_string());
            pre_conflicts.push(ConflictRecord {
                conflict_id: "c1".to_string(),
                conflict_type: "FORMAL_VERSION_FOUND".to_string(),
                field: "publication_version".to_string(),
                alternatives: vec![
                    ConflictAlternative {
                        value: cited_version.label.clone(),
                        version_id: Some(cited_version.version_id.clone()),
                        evidence_id: cited_version
                            .evidence_ids
                            .first()
                            .cloned()
                            .unwrap_or_default(),
                        label: Some("当前所引预印本 / Cited preprint".to_string()),
                    },
                    ConflictAlternative {
                        value: fv.label.clone(),
                        version_id: Some(fv.version_id.clone()),
                        evidence_id: fv.evidence_ids.first().cloned().unwrap_or_default(),
                        label: Some("已确认正式出版版本 / Confirmed formal version".to_string()),
                    },
                ],
                state: ConflictState::AutoResolved,
                selected_value: Some(fv.version_id.clone()),
                rule_id: "VERSION_02".to_string(),
                reason: "题名及完整作者序列相同，正式条目唯一。保留预印本核验结果，推荐正式版。".to_string(),
                created_at: Utc::now().to_rfc3339(),
            });
        }
    }

    // Conflict: Newer arXiv revision exists (`v1` cited while `v3` exists, or `v3` is newer than formal version, A21!)
    if newer_preprint_after_formal {
        if let (Some(fv), Some(lv)) = (formal_version, latest_version) {
            reason_codes.push("NEWER_PREPRINT_AFTER_FORMAL".to_string());
            pre_conflicts.push(ConflictRecord {
                conflict_id: format!("c:{}:post_formal_rev", entry_id),
                conflict_type: "NEWER_PREPRINT_AFTER_FORMAL".to_string(),
                field: "publication_version".to_string(),
                alternatives: vec![
                    ConflictAlternative {
                        value: fv.label.clone(),
                        version_id: Some(fv.version_id.clone()),
                        evidence_id: fv.evidence_ids.first().cloned().unwrap_or_default(),
                        label: Some("正式出版记录 / Formal publication".to_string()),
                    },
                    ConflictAlternative {
                        value: lv.label.clone(),
                        version_id: Some(lv.version_id.clone()),
                        evidence_id: lv.evidence_ids.first().cloned().unwrap_or_default(),
                        label: Some("晚于正式版的最新修订稿 / Newer post-formal revision".to_string()),
                    },
                ],
                state: ConflictState::Open,
                selected_value: None,
                rule_id: "VERSION_05".to_string(),
                reason: "最新稿晚于正式版，请选择引用对象（核验正式卷期/DOI/页码始终使用出版方记录，禁止拼接日期）。".to_string(),
                created_at: Utc::now().to_rfc3339(),
            });
        }
    } else if let (Some(explicit_v), Some(lv)) = (&norm.extracted_ids.arxiv_version, latest_version) {
        if let Some(latest_v) = &lv.arxiv_version {
            if latest_v != explicit_v && lv.version_id == cited_version.version_id {
                reason_codes.push("NEWER_ARXIV_REVISION_EXISTS".to_string());
                pre_conflicts.push(ConflictRecord {
                    conflict_id: format!("c:{}:arxiv_rev", entry_id),
                    conflict_type: "FORMAL_VERSION_FOUND".to_string(),
                    field: "arxiv_version".to_string(),
                    alternatives: vec![
                        ConflictAlternative {
                            value: explicit_v.clone(),
                            version_id: Some(cited_version.version_id.clone()),
                            evidence_id: cited_version.evidence_ids.first().cloned().unwrap_or_default(),
                            label: Some("输入指定版本 / Cited revision".to_string()),
                        },
                        ConflictAlternative {
                            value: latest_v.clone(),
                            version_id: Some(lv.version_id.clone()),
                            evidence_id: lv.evidence_ids.first().cloned().unwrap_or_default(),
                            label: Some("最新预印本修订 / Latest revision".to_string()),
                        },
                    ],
                    state: ConflictState::AutoResolved,
                    selected_value: Some(lv.version_id.clone()),
                    rule_id: "VERSION_03".to_string(),
                    reason: format!("存在更新版本 {}，建议人工核对是否仍需固定引用 {}。", latest_v, explicit_v),
                    created_at: Utc::now().to_rfc3339(),
                });
            }
        }
    }

    // Multiple peer formal versions conflict (e.g. Conference + Extended Journal without clear target)
    if formal_candidates.len() > 1 && formal_version.is_none() {
        pre_conflicts.push(ConflictRecord {
            conflict_id: format!("c:{}:multi_formal", entry_id),
            conflict_type: "EXTENDED_VERSION_FOUND".to_string(),
            field: "publication_version".to_string(),
            alternatives: formal_candidates
                .iter()
                .map(|fc| ConflictAlternative {
                    value: fc.label.clone(),
                    version_id: Some(fc.version_id.clone()),
                    evidence_id: fc.evidence_ids.first().cloned().unwrap_or_default(),
                    label: fc.venue.clone(),
                })
                .collect(),
            state: ConflictState::Open,
            selected_value: None,
            rule_id: "VERSION_06".to_string(),
            reason: "检测到多个正式发表/扩展版本，不按最大年份强行替代，请人工确认目标版本。".to_string(),
            created_at: Utc::now().to_rfc3339(),
        });
    }

    // Check MIXED_VERSION: user declared a formal conference/journal entry (`@inproceedings`/`booktitle`),
    // yet supplied the preprint year or `10.48550/arXiv.*` DOI! (Sec 5.3)
    if cited_version.version_type != "PREPRINT" {
        let input_has_arxiv_doi = norm
            .extracted_ids
            .doi
            .as_deref()
            .map(|d| d.starts_with("10.48550/arxiv."))
            .unwrap_or(false);
        let preprint_sibling = work_versions.iter().find(|v| v.version_type == "PREPRINT");
        let input_year_matches_preprint_only = match (
            norm.normalized_fields
                .get("year")
                .and_then(|y| y.parse::<i32>().ok()),
            cited_version.year,
            preprint_sibling.and_then(|p| p.year),
        ) {
            (Some(iy), Some(fy), Some(py)) if iy != fy && iy == py => true,
            _ => false,
        };

        if input_has_arxiv_doi || input_year_matches_preprint_only {
            reason_codes.push("MIXED_VERSION_METADATA".to_string());
            let mut alts = vec![ConflictAlternative {
                value: cited_version.label.clone(),
                version_id: Some(cited_version.version_id.clone()),
                evidence_id: cited_version.evidence_ids.first().cloned().unwrap_or_default(),
                label: Some("完整一致的正式版记录 / Consistent formal record".to_string()),
            }];
            if let Some(pp) = preprint_sibling {
                alts.push(ConflictAlternative {
                    value: pp.label.clone(),
                    version_id: Some(pp.version_id.clone()),
                    evidence_id: pp.evidence_ids.first().cloned().unwrap_or_default(),
                    label: Some("对应预印本记录 / Preprint record".to_string()),
                });
            }
            pre_conflicts.push(ConflictRecord {
                conflict_id: format!("c:{}:mixed", entry_id),
                conflict_type: "MIXED_VERSION".to_string(),
                field: if input_has_arxiv_doi { "doi" } else { "year" }.to_string(),
                alternatives: alts,
                state: ConflictState::AutoResolved,
                selected_value: Some(cited_version.version_id.clone()),
                rule_id: "MIXED_01".to_string(),
                reason: "正式出版物容器混用了预印本年份或预印本 DOI；已按明确声明的正式版核验，禁止跨版本拼接字段。".to_string(),
                created_at: Utc::now().to_rfc3339(),
            });
        }
    }

    // Intra-version authoritative source disagreement (Section 8.3 / A06!)
    let disputed_fields = disputed_by_version
        .get(&cited_version.version_id)
        .cloned()
        .unwrap_or_default();
    emit_intra_version_disputes(
        entry_id,
        &cited_version.version_id,
        &disputed_fields,
        &mut pre_conflicts,
    );

    // Path A / Path B / Index-Only existence determination (Sec 4.2):
    // - Only ID provided (no user title) confirms record exists, but requires review to confirm user's intended work!
    let has_direct_or_registry = work_versions
        .iter()
        .any(|v| has_authoritative_role(v, &bundle.evidence));

    let existence = if has_direct_or_registry {
        if bundle.recovered_title_from_id.is_some() {
            reason_codes.push("ID_ONLY_RECORD_EXISTS_INTENT_UNCONFIRMED".to_string());
        }
        ExistenceStatus::Confirmed
    } else {
        reason_codes.push("INDEX_ONLY_EVIDENCE".to_string());
        ExistenceStatus::IndexOnly
    };

    let updated_v_status = if formal_version_id.is_some() && cited_version.version_type == "PREPRINT" {
        "FOUND".to_string()
    } else {
        bundle.version_search_status.clone()
    };

    ResolutionOutput {
        existence,
        versions: merged_versions,
        version_links,
        cited_version_id,
        formal_version_id,
        latest_version_id,
        preferred_version_id,
        version_search_status: updated_v_status,
        pre_conflicts,
        disputed_source_fields: disputed_fields,
        must_disambiguate: false,
        reason_codes,
    }
}

fn emit_intra_version_disputes(
    entry_id: &str,
    version_id: &str,
    disputed_fields: &BTreeMap<String, Vec<(String, String, SourceRole)>>,
    pre_conflicts: &mut Vec<ConflictRecord>,
) {
    for (field, vals) in disputed_fields {
        // Determine if one strictly outranks the other (DIRECT > REGISTRY/INDEX) or if equal-tier authoritative sources conflict!
        let has_direct = vals.iter().any(|(_, _, r)| *r == SourceRole::Direct);
        let direct_vals: BTreeSet<&str> = vals
            .iter()
            .filter(|(_, _, r)| *r == SourceRole::Direct)
            .map(|(v, _, _)| v.as_str())
            .collect();
        let reg_vals: BTreeSet<&str> = vals
            .iter()
            .filter(|(_, _, r)| matches!(r, SourceRole::Direct | SourceRole::Registry))
            .map(|(v, _, _)| v.as_str())
            .collect();

        let alts: Vec<ConflictAlternative> = vals
            .iter()
            .map(|(val, ev_id, role)| ConflictAlternative {
                value: val.clone(),
                version_id: Some(version_id.to_string()),
                evidence_id: ev_id.clone(),
                label: Some(format!("{:?}", role)),
            })
            .collect();

        if has_direct && direct_vals.len() == 1 && vals.len() > 1 {
            // Publisher/official DIRECT record overrides INDEX discrepancy (Sec 5.3 row 4: AUTO_RESOLVED, still logs both!)
            let chosen = (*direct_vals.iter().next().unwrap()).to_string();
            pre_conflicts.push(ConflictRecord {
                conflict_id: format!("c:{}:src_resolved:{}", entry_id, field),
                conflict_type: "SOURCE_DISAGREEMENT".to_string(),
                field: field.clone(),
                alternatives: alts,
                state: ConflictState::AutoResolved,
                selected_value: Some(chosen),
                rule_id: "SOURCE_PRIO_01".to_string(),
                reason: "同一版本官方出版记录与索引记录不一致；按优先级采信官方直接记录，并保留双方原始证据。".to_string(),
                created_at: Utc::now().to_rfc3339(),
            });
        } else if reg_vals.len() > 1 || direct_vals.len() > 1 || (!has_direct && vals.len() > 1) {
            // Equal-tier or official vs registry conflict that cannot be auto-adjudicated (Sec 8.3 / A06!)
            pre_conflicts.push(ConflictRecord {
                conflict_id: format!("c:{}:src_open:{}", entry_id, field),
                conflict_type: "SOURCE_DISAGREEMENT".to_string(),
                field: field.clone(),
                alternatives: alts,
                state: ConflictState::Open,
                selected_value: None,
                rule_id: "SOURCE_DISPUTE_01".to_string(),
                reason: format!(
                    "多个同级权威来源在字段 `{}` 上记录不一致且无勘误说明，保持未决，不自动修复。",
                    field
                ),
                created_at: Utc::now().to_rfc3339(),
            });
        }
    }
}

fn has_authoritative_role(cand: &CandidateVersion, evidence: &[EvidenceRecord]) -> bool {
    if matches!(cand.source_role, SourceRole::Direct | SourceRole::Registry) {
        return true;
    }
    cand.evidence_ids.iter().any(|eid| {
        evidence
            .iter()
            .find(|ev| &ev.evidence_id == eid)
            .map(|ev| matches!(ev.source_role, SourceRole::Direct | SourceRole::Registry))
            .unwrap_or(false)
    })
}

fn merge_compatible_candidates(
    raw_cands: &[CandidateVersion],
    evidence: &[EvidenceRecord],
) -> (
    Vec<CandidateVersion>,
    BTreeMap<String, BTreeMap<String, Vec<(String, String, SourceRole)>>>,
) {
    let mut merged: Vec<CandidateVersion> = Vec::new();
    let mut field_observations: BTreeMap<String, BTreeMap<String, Vec<(String, String, SourceRole)>>> =
        BTreeMap::new();

    for cand in raw_cands {
        let match_idx = merged.iter().position(|m| can_merge_same_version(m, cand));
        let ev_id = cand.evidence_ids.first().cloned().unwrap_or_default();
        let role = evidence
            .iter()
            .find(|e| e.evidence_id == ev_id)
            .map(|e| e.source_role)
            .unwrap_or(cand.source_role);

        let target_vid = if let Some(idx) = match_idx {
            let m = &mut merged[idx];
            // Prefer canonical ACL version_id (`acl:...`) when merging ACL + Crossref(`10.18653/v1/...`) + DBLP!
            if m.acl_id.is_none() && cand.acl_id.is_some() {
                m.acl_id = cand.acl_id.clone();
                m.version_id = format!("acl:{}", cand.acl_id.as_ref().unwrap());
            }
            if m.doi.is_none() && cand.doi.is_some() {
                m.doi = cand.doi.clone();
            }
            if m.arxiv_id.is_none() && cand.arxiv_id.is_some() {
                m.arxiv_id = cand.arxiv_id.clone();
            }
            if m.arxiv_version.is_none() && cand.arxiv_version.is_some() {
                m.arxiv_version = cand.arxiv_version.clone();
            }
            if m.version_type == "PREPRINT" {
                if let Some(ax) = &m.arxiv_id {
                    m.version_id = format!("arxiv:{}", ax);
                }
            }
            if m.dblp_key.is_none() && cand.dblp_key.is_some() {
                m.dblp_key = cand.dblp_key.clone();
            }
            if role_rank(role) > role_rank(m.source_role) {
                m.source_role = role;
                if cand.venue.is_some() {
                    m.venue = cand.venue.clone();
                }
                if cand.track.is_some() {
                    m.track = cand.track.clone();
                }
                if cand.pages.is_some() {
                    m.pages = cand.pages.clone();
                }
                if cand.publisher.is_some() {
                    m.publisher = cand.publisher.clone();
                }
                if cand.canonical_url.is_some() {
                    m.canonical_url = cand.canonical_url.clone();
                }
            } else {
                if m.pages.is_none() {
                    m.pages = cand.pages.clone();
                }
                if m.article_number.is_none() {
                    m.article_number = cand.article_number.clone();
                }
                if m.volume.is_none() {
                    m.volume = cand.volume.clone();
                }
                if m.number.is_none() {
                    m.number = cand.number.clone();
                }
                if m.publisher.is_none() {
                    m.publisher = cand.publisher.clone();
                }
                if m.track.is_none() {
                    m.track = cand.track.clone();
                }
            }
            if m.isbn.is_none() && cand.isbn.is_some() {
                m.isbn = cand.isbn.clone();
            }
            if m.editors.is_empty() && !cand.editors.is_empty() {
                m.editors = cand.editors.clone();
            }
            if m.authors.is_empty() && !cand.authors.is_empty() {
                m.authors = cand.authors.clone();
            }
            if let Some(cp) = &cand.publisher {
                if !m.alt_publishers.iter().any(|ep| ep.eq_ignore_ascii_case(cp)) {
                    m.alt_publishers.push(cp.clone());
                }
                if m.publisher
                    .as_deref()
                    .map(is_pod_or_facsimile_reprint_publisher)
                    .unwrap_or(true)
                    && !is_pod_or_facsimile_reprint_publisher(cp)
                {
                    m.publisher = Some(cp.clone());
                }
            }
            for ap in &cand.alt_publishers {
                if !m.alt_publishers.iter().any(|ep| ep.eq_ignore_ascii_case(ap)) {
                    m.alt_publishers.push(ap.clone());
                }
            }
            if let Some(cy) = cand.year {
                if !m.alt_years.contains(&cy) {
                    m.alt_years.push(cy);
                }
            }
            for &ay in &cand.alt_years {
                if !m.alt_years.contains(&ay) {
                    m.alt_years.push(ay);
                }
            }
            for eid in &cand.evidence_ids {
                if !m.evidence_ids.contains(eid) {
                    m.evidence_ids.push(eid.clone());
                }
            }
            m.version_id.clone()
        } else {
            let mut cloned = cand.clone();
            if let Some(cy) = cloned.year {
                if !cloned.alt_years.contains(&cy) {
                    cloned.alt_years.insert(0, cy);
                }
            }
            if let Some(cp) = &cloned.publisher {
                if !cloned
                    .alt_publishers
                    .iter()
                    .any(|ep| ep.eq_ignore_ascii_case(cp))
                {
                    cloned.alt_publishers.insert(0, cp.clone());
                }
            }
            let vid = cloned.version_id.clone();
            merged.push(cloned);
            vid
        };

        // Record observed field values per merged version to detect intra-version source conflicts (Sec 8.3 / A06)
        let entry_obs = field_observations.entry(target_vid).or_default();
        if let Some(p) = &cand.pages {
            push_unique_obs(entry_obs.entry("pages".to_string()).or_default(), p, &ev_id, role);
        }
        if cand.version_type != "BOOK_FORMAL" {
            if let Some(y) = cand.year {
                push_unique_obs(
                    entry_obs.entry("year".to_string()).or_default(),
                    &y.to_string(),
                    &ev_id,
                    role,
                );
            }
        }
        if let Some(vol) = &cand.volume {
            push_unique_obs(entry_obs.entry("volume".to_string()).or_default(), vol, &ev_id, role);
        }
    }

    // Filter `field_observations` down to fields that genuinely have >= 2 distinct values!
    let mut disputes: BTreeMap<String, BTreeMap<String, Vec<(String, String, SourceRole)>>> =
        BTreeMap::new();
    for (vid, fmap) in field_observations {
        let mut v_disputes = BTreeMap::new();
        for (field, list) in fmap {
            let distinct: BTreeSet<&str> = list.iter().map(|(v, _, _)| v.as_str()).collect();
            if distinct.len() >= 2 {
                v_disputes.insert(field, list);
            }
        }
        if !v_disputes.is_empty() {
            disputes.insert(vid, v_disputes);
        }
    }

    (merged, disputes)
}

fn push_unique_obs(
    list: &mut Vec<(String, String, SourceRole)>,
    val: &str,
    ev_id: &str,
    role: SourceRole,
) {
    if !list.iter().any(|(v, e, _)| v == val && e == ev_id) {
        list.push((val.to_string(), ev_id.to_string(), role));
    }
}

fn role_rank(r: SourceRole) -> u8 {
    match r {
        SourceRole::Direct => 4,
        SourceRole::Registry => 3,
        SourceRole::Index => 2,
        SourceRole::LinkOnly => 1,
    }
}

fn can_merge_same_version(a: &CandidateVersion, b: &CandidateVersion) -> bool {
    // Never merge a PREPRINT with a formal publication!
    if (a.version_type == "PREPRINT") != (b.version_type == "PREPRINT") {
        return false;
    }
    // Never merge if titles conflict
    if title_similarity(&a.title, &b.title) < 0.85 {
        return false;
    }
    // Same arXiv ID on PREPRINT records: unversioned mirrors (`10.48550/arxiv.*` from S2/OpenAlex/DataCite/DBLP)
    // merge into the versioned arXiv record (`v1`), while explicit distinct revisions (`v1` != `v3`) stay distinct (A21)!
    let eff_ax_a = a
        .arxiv_id
        .clone()
        .or_else(|| a.doi.as_deref().and_then(extract_arxiv_from_doi).map(|x| x.0));
    let eff_ax_b = b
        .arxiv_id
        .clone()
        .or_else(|| b.doi.as_deref().and_then(extract_arxiv_from_doi).map(|x| x.0));
    if a.version_type == "PREPRINT" && b.version_type == "PREPRINT" {
        if let (Some(axa), Some(axb)) = (&eff_ax_a, &eff_ax_b) {
            if axa.eq_ignore_ascii_case(axb) {
                match (&a.arxiv_version, &b.arxiv_version) {
                    (Some(va), Some(vb)) => return va == vb,
                    _ => return true,
                }
            }
        }
    }

    // Same DOI -> same version (unless one has a DIFFERENT DOI! Sec 4.2: "不同 DOI 不直接合并")
    match (&a.doi, &b.doi) {
        (Some(da), Some(db)) => return da == db,
        _ => {}
    }
    // Same ACL ID (or one has `10.18653/v1/<ACL_ID>`)
    if let (Some(aa), Some(ab)) = (&a.acl_id, &b.acl_id) {
        if aa.eq_ignore_ascii_case(ab) {
            return true;
        }
    }
    if let (Some(aa), Some(db)) = (&a.acl_id, &b.doi) {
        if db.eq_ignore_ascii_case(&format!("10.18653/v1/{}", aa)) {
            return true;
        }
    }
    if let (Some(da), Some(ab)) = (&a.doi, &b.acl_id) {
        if da.eq_ignore_ascii_case(&format!("10.18653/v1/{}", ab)) {
            return true;
        }
    }
    if let (Some(axa), Some(axb)) = (&eff_ax_a, &eff_ax_b) {
        if axa.eq_ignore_ascii_case(axb) {
            match (&a.arxiv_version, &b.arxiv_version) {
                (Some(va), Some(vb)) => return va == vb,
                _ => return true,
            }
        }
    }
    if let (Some(ia), Some(ib)) = (&a.isbn, &b.isbn) {
        if isbns_equivalent(ia, ib) {
            return true;
        }
    }
    if a.version_type == "BOOK_FORMAL"
        && b.version_type == "BOOK_FORMAL"
        && title_similarity(&a.title, &b.title) >= 0.94
        && (a.doi.is_none() || b.doi.is_none())
        && !a.authors.is_empty()
        && !b.authors.is_empty()
        && author_sequence_f1(&a.authors, &b.authors) >= 0.88
    {
        return true;
    }
    // Same formal publication across ACL/Crossref (with DOI) and DBLP (when DBLP record omitted DOI)
    if a.version_type != "PREPRINT"
        && a.year.is_some()
        && a.year == b.year
        && title_similarity(&a.title, &b.title) >= 0.97
        && author_sequence_f1(&a.authors, &b.authors) >= 0.92
        && (a.doi.is_none() || b.doi.is_none())
    {
        return true;
    }
    false
}

/// Weighted ranking formula from Section 4.2: `0.60 * title + 0.30 * author + 0.05 * year + 0.05 * venue`,
/// removing missing input fields from the denominator.
fn score_candidate_against_input(
    cand: &CandidateVersion,
    norm: &NormalizedEntryData,
    user_title: Option<&str>,
) -> f64 {
    let mut num = 0.0;
    let mut den = 0.0;

    if let Some(ut) = user_title {
        let mut t_sim = title_similarity(ut, &cand.title);
        if norm.resource_category == ResourceCategory::BookChapter
            && cand.version_type == "BOOK_FORMAL"
        {
            if let Some(bt) = norm.normalized_fields.get("booktitle") {
                t_sim = t_sim.max(title_similarity(bt, &cand.title) * 0.96);
            }
        }
        if !title_numbers_compatible(ut, &cand.title)
            && !(norm.resource_category == ResourceCategory::BookChapter
                && cand.version_type == "BOOK_FORMAL")
        {
            t_sim *= 0.65; // Penalize differing version/dataset numbers heavily
        }
        num += 0.60 * t_sim;
        den += 0.60;
    }

    let eff_user_authors = if !norm.authors.is_empty() {
        &norm.authors
    } else {
        &norm.editors
    };
    let eff_cand_authors = if !cand.authors.is_empty() {
        &cand.authors
    } else {
        &cand.editors
    };
    if !eff_user_authors.is_empty() && !eff_cand_authors.is_empty() {
        let a_sim = author_sequence_f1(eff_user_authors, eff_cand_authors);
        num += 0.30 * a_sim;
        den += 0.30;
    } else if !eff_user_authors.is_empty() && eff_cand_authors.is_empty() {
        // Penalize authorless records (such as anonymous journal book reviews) relative to authored records
        den += 0.15;
    }

    if cand.version_type == "BOOK_REVIEW"
        || (norm.resource_category == ResourceCategory::Book
            && matches!(cand.version_type.as_str(), "JOURNAL_FORMAL" | "CONFERENCE_FORMAL"))
    {
        num *= 0.70;
    }

    if let Some(iy) = norm
        .normalized_fields
        .get("year")
        .and_then(|y| y.parse::<i32>().ok())
    {
        if cand.alt_years.contains(&iy) || cand.year == Some(iy) {
            num += 0.05 * 1.0;
            den += 0.05;
        } else if let Some(cy) = cand.year {
            let y_sim = if (iy - cy).abs() == 1 { 0.5 } else { 0.0 };
            num += 0.05 * y_sim;
            den += 0.05;
        }
    }

    let input_venue = norm
        .normalized_fields
        .get("booktitle")
        .or_else(|| norm.normalized_fields.get("journal"));
    if let (Some(iv), Some(cv)) = (input_venue, &cand.venue) {
        let v_sim = title_similarity(iv, cv);
        num += 0.05 * v_sim;
        den += 0.05;
    }

    if den == 0.0 {
        0.5
    } else {
        num / den
    }
}

fn find_input_id_target(
    merged: &[CandidateVersion],
    norm: &NormalizedEntryData,
) -> Option<CandidateVersion> {
    if let Some(doi) = &norm.extracted_ids.doi {
        if let Some(c) = merged.iter().find(|c| c.doi.as_deref() == Some(doi.as_str())) {
            return Some(c.clone());
        }
        if let Some((ax_from_doi, _)) = extract_arxiv_from_doi(doi) {
            if let Some(c) = merged.iter().find(|c| {
                c.arxiv_id
                    .as_deref()
                    .map(|a| a.eq_ignore_ascii_case(&ax_from_doi))
                    .unwrap_or(false)
            }) {
                return Some(c.clone());
            }
        }
    }
    if let Some(acl) = &norm.extracted_ids.acl_id {
        if let Some(c) = merged.iter().find(|c| {
            c.acl_id
                .as_deref()
                .map(|a| a.eq_ignore_ascii_case(acl))
                .unwrap_or(false)
        }) {
            return Some(c.clone());
        }
    }
    if let Some(ax) = &norm.extracted_ids.arxiv_id {
        if let Some(c) = merged.iter().find(|c| {
            c.arxiv_id
                .as_deref()
                .map(|a| a.eq_ignore_ascii_case(ax))
                .unwrap_or(false)
        }) {
            return Some(c.clone());
        }
    }
    if let Some(isbn) = &norm.extracted_ids.isbn {
        if let Some(c) = merged.iter().find(|c| {
            c.isbn
                .as_deref()
                .map(|ci| isbns_equivalent(ci, isbn))
                .unwrap_or(false)
        }) {
            return Some(c.clone());
        }
    }
    None
}

/// Evaluates whether two distinct versions (e.g. an arXiv preprint and an ACL/IEEE conference paper,
/// or `arXiv v1` and `arXiv v3`) belong to the SAME underlying scholarly work (Sec 5.1 step 4).
fn are_same_work_versions(
    a: &CandidateVersion,
    b: &CandidateVersion,
    evidence: &[EvidenceRecord],
) -> bool {
    // Same arXiv base ID (`v1` vs `v3`)
    if let (Some(axa), Some(axb)) = (&a.arxiv_id, &b.arxiv_id) {
        if axa.eq_ignore_ascii_case(axb) {
            return true;
        }
    }

    // Explicit verified relation in arXiv (`related_formal_doi`) or Crossref (`related_doi`)
    for (src, dst) in [(a, b), (b, a)] {
        if let Some(dst_doi) = &dst.doi {
            let linked = src.evidence_ids.iter().any(|eid| {
                evidence
                    .iter()
                    .find(|ev| &ev.evidence_id == eid)
                    .and_then(|ev| {
                        ev.observed_fields
                            .get("related_formal_doi")
                            .or_else(|| ev.observed_fields.get("related_doi"))
                    })
                    .map(|rd| rd.eq_ignore_ascii_case(dst_doi))
                    .unwrap_or(false)
            });
            if linked && title_similarity(&a.title, &b.title) >= 0.78 {
                return true;
            }
        }
    }

    // Strict automatic association rule (Sec 5.1.4): normalized title AND full ordered author sequence match,
    // OR two editions of the same `BOOK_FORMAL` monograph!
    let t_sim = title_similarity(&a.title, &b.title);
    let nums_same = title_numbers_compatible(&a.title, &b.title);
    if a.version_type == "BOOK_FORMAL" && b.version_type == "BOOK_FORMAL" && nums_same {
        let core_sim = title_similarity(
            &strip_book_series_descriptors(&a.title),
            &strip_book_series_descriptors(&b.title),
        );
        if core_sim >= 0.94 {
            if a.authors.is_empty() || b.authors.is_empty() {
                if let (Some(pa), Some(pb)) = (&a.publisher, &b.publisher) {
                    if title_similarity(pa, pb) >= 0.85 {
                        return true;
                    }
                }
            } else if author_sequence_f1(&a.authors, &b.authors) >= 0.80 {
                return true;
            }
        }
    }
    let a_f1 = if !a.authors.is_empty() && !b.authors.is_empty() {
        author_sequence_f1(&a.authors, &b.authors)
    } else {
        0.0
    };
    let same_author_count = a.authors.len() == b.authors.len();

    t_sim >= 0.96 && nums_same && a_f1 >= 0.95 && same_author_count
}

fn select_cited_version(
    work_versions: &[CandidateVersion],
    norm: &NormalizedEntryData,
) -> CandidateVersion {
    // 1. If user explicitly cited an arXiv entry (ResourceCategory::Preprint) or gave only arXiv ID without formal venue:
    if norm.resource_category == ResourceCategory::Preprint {
        if let Some(explicit_v) = &norm.extracted_ids.arxiv_version {
            if let Some(v_exact) = work_versions
                .iter()
                .find(|v| v.version_type == "PREPRINT" && v.arxiv_version.as_ref() == Some(explicit_v))
            {
                return v_exact.clone();
            }
        }
        if let Some(pp) = work_versions.iter().find(|v| v.version_type == "PREPRINT") {
            return pp.clone();
        }
    }

    // 2. For books (`@book` / `@inbook`), lock the edition matching the user's cited `year` / `isbn`!
    if matches!(
        norm.resource_category,
        ResourceCategory::Book | ResourceCategory::BookChapter
    ) {
        if let Some(isbn) = &norm.extracted_ids.isbn {
            if let Some(bv) = work_versions.iter().find(|v| {
                v.isbn
                    .as_deref()
                    .map(|ci| isbns_equivalent(ci, isbn))
                    .unwrap_or(false)
            }) {
                return bv.clone();
            }
        }
        if let Some(iy) = norm
            .normalized_fields
            .get("year")
            .and_then(|y| y.parse::<i32>().ok())
        {
            if let Some(exact_ed) = work_versions
                .iter()
                .find(|v| v.year == Some(iy) || v.alt_years.contains(&iy))
            {
                return exact_ed.clone();
            }
        }
    }

    // 3. If user explicitly declared a formal venue (`booktitle` or non-CoRR `journal`) or formal DOI:
    if matches!(
        norm.resource_category,
        ResourceCategory::ConferencePaper | ResourceCategory::JournalPaper
    ) {
        if let Some(fv) = work_versions.iter().find(|v| v.version_type != "PREPRINT") {
            return fv.clone();
        }
    }

    // 3. Fallback to ID match or top-scored version
    if let Some(doi) = &norm.extracted_ids.doi {
        if let Some(dv) = work_versions.iter().find(|v| v.doi.as_deref() == Some(doi.as_str())) {
            return dv.clone();
        }
    }
    work_versions[0].clone()
}

fn pick_latest_version<'a>(
    work_versions: &'a [CandidateVersion],
    formal_opt: Option<&'a CandidateVersion>,
) -> Option<&'a CandidateVersion> {
    work_versions.iter().max_by(|a, b| {
        let ya = a.year.unwrap_or(0);
        let yb = b.year.unwrap_or(0);
        if ya != yb {
            return ya.cmp(&yb);
        }
        // Within same year, compare explicit arXiv revision numbers (`v3` > `v1`), and formal > earlier preprint
        let va = parse_arxiv_v_num(a.arxiv_version.as_deref());
        let vb = parse_arxiv_v_num(b.arxiv_version.as_deref());
        if a.arxiv_id.is_some() && a.arxiv_id == b.arxiv_id && va != vb {
            return va.cmp(&vb);
        }
        let a_is_formal = formal_opt
            .map(|f| f.version_id == a.version_id)
            .unwrap_or(a.version_type != "PREPRINT");
        let b_is_formal = formal_opt
            .map(|f| f.version_id == b.version_id)
            .unwrap_or(b.version_type != "PREPRINT");
        a_is_formal.cmp(&b_is_formal)
    })
}

fn parse_arxiv_v_num(v: Option<&str>) -> u32 {
    v.and_then(|s| s.trim_start_matches('v').parse::<u32>().ok())
        .unwrap_or(0)
}

/// Recomputes cross-entry confirmed `DUPLICATE_VERSION` and `MULTIPLE_VERSIONS` groups across the file
/// after verification completes (Section 4.2, 4.3, A13, A22).
/// Group of size `n` in `DUPLICATE_VERSION` contributes `(1 group, n entries, n-1 reducible entries)`.
/// `MULTIPLE_VERSIONS` (e.g. formal paper + its arXiv preprint both cited) are reported separately and NOT counted as reducible duplicates!
pub fn compute_verified_duplicate_groups(
    run_id: &str,
    local_groups: &[DuplicateGroupView],
    entries: &[EntryVerificationResult],
) -> Vec<DuplicateGroupView> {
    let mut out: Vec<DuplicateGroupView> = local_groups
        .iter()
        .filter(|g| {
            matches!(
                g.group_kind,
                DuplicateGroupKind::DuplicateBibkey | DuplicateGroupKind::NearDuplicate
            )
        })
        .cloned()
        .collect();

    // 1. Confirmed Same-Version Duplicates (`DUPLICATE_VERSION`)
    let mut by_cited_vid: BTreeMap<String, Vec<&EntryVerificationResult>> = BTreeMap::new();
    for e in entries {
        if matches!(
            e.existence,
            ExistenceStatus::Confirmed | ExistenceStatus::IndexOnly
        ) {
            if let Some(cvid) = &e.cited_version_id {
                // Include explicit arxiv_version if present so v1 vs v3 aren't treated as same version
                let key = match &e.extracted_ids.arxiv_version {
                    Some(v) if cvid.starts_with("arxiv:") => format!("{}:{}", cvid, v),
                    _ => cvid.clone(),
                };
                by_cited_vid.entry(key).or_default().push(e);
            }
        }
    }

    let mut same_ver_entry_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut dv_idx = 0usize;
    for (vid, list) in &by_cited_vid {
        if list.len() >= 2 {
            dv_idx += 1;
            let keep_id = list
                .iter()
                .max_by_key(|e| {
                    let ok_bonus = usize::from(e.incorrect_fields.is_empty() && e.missing_core.is_empty()) * 10;
                    (ok_bonus + e.normalized_fields.len(), usize::MAX - e.ordinal)
                })
                .map(|e| e.entry_id.clone());

            for a in list {
                for b in list {
                    if a.entry_id < b.entry_id {
                        same_ver_entry_pairs.insert((a.entry_id.clone(), b.entry_id.clone()));
                    }
                }
            }

            let members = list
                .iter()
                .map(|e| DuplicateMemberView {
                    role: if Some(&e.entry_id) == keep_id.as_ref() {
                        "RECOMMENDED_KEEP".to_string()
                    } else {
                        "DUPLICATE".to_string()
                    },
                    entry_id: e.entry_id.clone(),
                    ordinal: e.ordinal,
                    bibkey: e.bibkey.clone(),
                    title: e.normalized_fields.get("title").cloned().unwrap_or_default(),
                })
                .collect();

            out.push(DuplicateGroupView {
                group_id: format!("{}:dupver:{}", run_id, dv_idx),
                group_kind: DuplicateGroupKind::DuplicateVersion,
                basis: format!(
                    "已确认指向同一出版版本 `{}`（涉及 {} 条，可减少 {} 条）",
                    vid,
                    list.len(),
                    list.len() - 1
                ),
                recommended_keep_entry_id: keep_id,
                kept_entry_id: None,
                members,
                field_diffs: diff_verified_entries(list),
                review_state: ReviewState::Pending,
            });
        }
    }

    // 2. Confirmed Same-Work Multi-Version Citations (`MULTIPLE_VERSIONS`: e.g. Preprint + Formal both in .bib!)
    // Group entries that share a common `formal_version_id` or overlapping `versions[].version_id` while having DIFFERENT `cited_version_id`!
    let mut mv_clusters: Vec<Vec<&EntryVerificationResult>> = Vec::new();
    for i in 0..entries.len() {
        let ei = &entries[i];
        if !matches!(ei.existence, ExistenceStatus::Confirmed | ExistenceStatus::IndexOnly) {
            continue;
        }
        for j in (i + 1)..entries.len() {
            let ej = &entries[j];
            if !matches!(ej.existence, ExistenceStatus::Confirmed | ExistenceStatus::IndexOnly) {
                continue;
            }
            if ei.cited_version_id.is_none() || ej.cited_version_id.is_none() {
                continue;
            }
            let same_cited = ei.cited_version_id == ej.cited_version_id
                && ei.extracted_ids.arxiv_version == ej.extracted_ids.arxiv_version;
            if same_cited {
                continue; // Handled in DUPLICATE_VERSION
            }
            if share_work_lineage(ei, ej) {
                if let Some(cluster) = mv_clusters
                    .iter_mut()
                    .find(|c| c.iter().any(|x| x.entry_id == ei.entry_id || x.entry_id == ej.entry_id))
                {
                    if !cluster.iter().any(|x| x.entry_id == ei.entry_id) {
                        cluster.push(ei);
                    }
                    if !cluster.iter().any(|x| x.entry_id == ej.entry_id) {
                        cluster.push(ej);
                    }
                } else {
                    mv_clusters.push(vec![ei, ej]);
                }
            }
        }
    }

    for (m_idx, mut cluster) in mv_clusters.into_iter().enumerate() {
        cluster.sort_by_key(|e| e.ordinal);
        let formal_keep = cluster
            .iter()
            .find(|e| {
                e.cited_version_id.is_some() && e.cited_version_id == e.formal_version_id
            })
            .map(|e| e.entry_id.clone());

        let members = cluster
            .iter()
            .map(|e| DuplicateMemberView {
                role: if Some(&e.entry_id) == formal_keep.as_ref() {
                    "FORMAL_EDITION".to_string()
                } else {
                    "RELATED_EDITION".to_string()
                },
                entry_id: e.entry_id.clone(),
                ordinal: e.ordinal,
                bibkey: e.bibkey.clone(),
                title: e.normalized_fields.get("title").cloned().unwrap_or_default(),
            })
            .collect();

        for a in &cluster {
            for b in &cluster {
                if a.entry_id < b.entry_id {
                    same_ver_entry_pairs.insert((a.entry_id.clone(), b.entry_id.clone()));
                }
            }
        }

        out.push(DuplicateGroupView {
            group_id: format!("{}:multiver:{}", run_id, m_idx + 1),
            group_kind: DuplicateGroupKind::MultipleVersions,
            basis: "同一作品的不同版本（如预印本与正式版/修订稿）同时出现在参考文献中，请检查是否确需并引。".to_string(),
            recommended_keep_entry_id: formal_keep,
            kept_entry_id: None,
            members,
            field_diffs: diff_verified_entries(&cluster),
            review_state: ReviewState::Pending,
        });
    }

    // Also mark pairs covered by DUPLICATE_BIBKEY so we never emit duplicate cards for the same pair
    for g in &out {
        for a in &g.members {
            for b in &g.members {
                if a.entry_id < b.entry_id {
                    same_ver_entry_pairs.insert((a.entry_id.clone(), b.entry_id.clone()));
                }
            }
        }
    }

    let entry_by_id: BTreeMap<&str, &EntryVerificationResult> =
        entries.iter().map(|e| (e.entry_id.as_str(), e)).collect();

    // Keep offline LOCAL_SUSPECTED groups ONLY when:
    // 1. Their member pairs were NOT already covered by DUPLICATE_VERSION / MULTIPLE_VERSIONS / DUPLICATE_BIBKEY;
    // 2. Online verification has NOT proven the members to be two distinct formal publications (e.g. Monaghan 1992 vs 2005)!
    for lg in local_groups {
        if lg.group_kind == DuplicateGroupKind::LocalSuspected {
            let mut any_pair_covered = false;
            let mut all_pairs_distinct_formal = lg.members.len() >= 2;
            for i in 0..lg.members.len() {
                for j in (i + 1)..lg.members.len() {
                    let a = &lg.members[i].entry_id;
                    let b = &lg.members[j].entry_id;
                    let pair = if a < b {
                        (a.clone(), b.clone())
                    } else {
                        (b.clone(), a.clone())
                    };
                    if same_ver_entry_pairs.contains(&pair) {
                        any_pair_covered = true;
                    }
                    let proven_distinct = match (
                        entry_by_id.get(a.as_str()),
                        entry_by_id.get(b.as_str()),
                    ) {
                        (Some(ea), Some(eb)) => are_verified_distinct_formal_works(ea, eb),
                        _ => false,
                    };
                    if !proven_distinct {
                        all_pairs_distinct_formal = false;
                    }
                }
            }
            if !any_pair_covered && !all_pairs_distinct_formal {
                out.push(lg.clone());
            }
        }
    }

    out
}

fn are_verified_distinct_formal_works(
    a: &EntryVerificationResult,
    b: &EntryVerificationResult,
) -> bool {
    if !matches!(a.existence, ExistenceStatus::Confirmed | ExistenceStatus::IndexOnly)
        || !matches!(b.existence, ExistenceStatus::Confirmed | ExistenceStatus::IndexOnly)
    {
        return false;
    }
    if matches!(
        a.resource_category,
        ResourceCategory::Book | ResourceCategory::BookChapter | ResourceCategory::Preprint
    ) || matches!(
        b.resource_category,
        ResourceCategory::Book | ResourceCategory::BookChapter | ResourceCategory::Preprint
    ) {
        return false;
    }
    let (Some(ca_id), Some(cb_id)) = (&a.cited_version_id, &b.cited_version_id) else {
        return false;
    };
    if ca_id == cb_id {
        return false;
    }
    let Some(va) = a.versions.iter().find(|v| &v.version_id == ca_id) else {
        return false;
    };
    let Some(vb) = b.versions.iter().find(|v| &v.version_id == cb_id) else {
        return false;
    };
    if va.version_type == "PREPRINT" || vb.version_type == "PREPRINT" {
        return false;
    }
    if let (Some(da), Some(db)) = (&va.doi, &vb.doi) {
        if !da.eq_ignore_ascii_case(db) {
            return true;
        }
    }
    if let (Some(ya), Some(yb)) = (va.year, vb.year) {
        if (ya - yb).abs() >= 2 {
            return true;
        }
    }
    false
}

fn share_work_lineage(a: &EntryVerificationResult, b: &EntryVerificationResult) -> bool {
    if are_verified_distinct_formal_works(a, b) {
        return false;
    }
    if let (Some(fa), Some(fb)) = (&a.formal_version_id, &b.formal_version_id) {
        if fa == fb {
            return true;
        }
    }
    if let (Some(ca), Some(fb)) = (&a.cited_version_id, &b.formal_version_id) {
        if ca == fb {
            return true;
        }
    }
    if let (Some(fa), Some(cb)) = (&a.formal_version_id, &b.cited_version_id) {
        if fa == cb {
            return true;
        }
    }
    let a_is_prep = a
        .cited_version_id
        .as_ref()
        .and_then(|cid| a.versions.iter().find(|v| &v.version_id == cid))
        .map(|v| v.version_type == "PREPRINT")
        .unwrap_or(a.resource_category == ResourceCategory::Preprint);
    let b_is_prep = b
        .cited_version_id
        .as_ref()
        .and_then(|cid| b.versions.iter().find(|v| &v.version_id == cid))
        .map(|v| v.version_type == "PREPRINT")
        .unwrap_or(b.resource_category == ResourceCategory::Preprint);
    if !a_is_prep && !b_is_prep {
        return false;
    }
    let work_vids_a: BTreeSet<&str> = a
        .versions
        .iter()
        .filter(|v| v.work_id.is_some())
        .map(|v| v.version_id.as_str())
        .collect();
    let work_vids_b: BTreeSet<&str> = b
        .versions
        .iter()
        .filter(|v| v.work_id.is_some())
        .map(|v| v.version_id.as_str())
        .collect();
    !work_vids_a.is_disjoint(&work_vids_b)
}

fn diff_verified_entries(list: &[&EntryVerificationResult]) -> BTreeMap<String, Vec<String>> {
    let mut keys = BTreeSet::new();
    for e in list {
        for k in e.normalized_fields.keys() {
            keys.insert(k.clone());
        }
    }
    let mut diffs = BTreeMap::new();
    for k in keys {
        let vals: Vec<String> = list
            .iter()
            .map(|e| {
                e.normalized_fields
                    .get(&k)
                    .cloned()
                    .unwrap_or_else(|| "—".to_string())
            })
            .collect();
        let uniq: BTreeSet<&String> = vals.iter().collect();
        if uniq.len() > 1 {
            diffs.insert(k, vals);
        }
    }
    diffs
}

#[cfg(test)]
mod v050_tests {
    use super::*;
    use crate::ingest::parse_bibtex_bytes;
    use crate::normalize::normalize_parsed_entry;
    use crate::providers::{extract_arxiv_from_doi, is_preprint_doi, is_preprint_venue_name};

    #[test]
    fn test_preprint_doi_and_arxiv_mirror_merging_no_self_upgrade() {
        assert_eq!(
            extract_arxiv_from_doi("10.48550/arXiv.2406.00837"),
            Some(("2406.00837".to_string(), None))
        );
        assert!(is_preprint_doi("10.48550/arxiv.2406.00837"));
        assert!(is_preprint_doi("10.1101/2024.06.01.596123"));
        assert!(is_preprint_doi("10.21203/rs.3.rs-123456/v1"));
        assert!(is_preprint_doi("10.26434/chemrxiv-2024-abc"));
        assert!(is_preprint_doi("10.5281/zenodo.19604514"));
        assert!(is_preprint_doi("10.6084/m9.figshare.123456"));
        assert!(!is_preprint_doi("10.1101/gad.351234.123")); // CSH formal journal
        assert!(!is_preprint_doi("10.1007/978-3-030-55973-1_6")); // Springer formal proceedings
        assert!(is_preprint_venue_name("arXiv.org"));
        assert!(is_preprint_venue_name("CoRR"));
        assert!(is_preprint_venue_name(
            "Zenodo (CERN European Organization for Nuclear Research)"
        ));

        let bib = r#"@article{kastner2024arena3preprint,
          title={{Arena 3.0: Advancing social navigation in collaborative and highly dynamic environments}},
          author={K{\"a}stner, Linh and Shcherbyna, Volodymyr and others},
          journal={arXiv preprint arXiv:2406.00837},
          year={2024}
        }"#;
        let ing = parse_bibtex_bytes(bib.as_bytes(), Some("UTF-8")).unwrap();
        let norm = normalize_parsed_entry(&ing.entries[0]);

        let cand_arxiv = CandidateVersion {
            version_id: "arxiv:2406.00837".to_string(),
            work_id: None,
            version_type: "PREPRINT".to_string(),
            label: "arXiv 2024 (v1)".to_string(),
            title: "Arena 3.0: Advancing Social Navigation in Collaborative and Highly Dynamic Environments".to_string(),
            normalized_title: "arena 3 0 advancing social navigation in collaborative and highly dynamic environments".to_string(),
            authors: norm.authors.clone(),
            year: Some(2024),
            alt_years: vec![2024],
            date_type: Some("submitted".to_string()),
            date_raw: Some("2024-06-02".to_string()),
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
            doi: None,
            arxiv_id: Some("2406.00837".to_string()),
            arxiv_version: Some("v1".to_string()),
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: Some("https://arxiv.org/abs/2406.00837".to_string()),
            score: 0.0,
            match_track: "ID_PATH".to_string(),
            source_role: SourceRole::Direct,
            evidence_ids: vec!["ev:1:arxiv:2406.00837".to_string()],
        };

        let mut cand_s2_datacite = cand_arxiv.clone();
        cand_s2_datacite.version_id = "arxiv:2406.00837".to_string();
        cand_s2_datacite.label = "arXiv.org 2024".to_string();
        cand_s2_datacite.venue = Some("arXiv.org".to_string());
        cand_s2_datacite.doi = Some("10.48550/arxiv.2406.00837".to_string());
        cand_s2_datacite.arxiv_version = None;
        cand_s2_datacite.source_role = SourceRole::Index;
        cand_s2_datacite.evidence_ids = vec!["ev:1:s2:abc".to_string()];

        let bundle = EntryRetrievalBundle {
            candidates: vec![cand_arxiv, cand_s2_datacite],
            evidence: Vec::new(),
            attempts: vec![crate::models::ProviderAttemptLog {
                attempt_id: "a1".to_string(),
                entry_id: Some("run:1".to_string()),
                stage: "R1_ID".to_string(),
                round: 1,
                provider: "arxiv".to_string(),
                operation: "lookup_id".to_string(),
                sanitized_query: "2406.00837".to_string(),
                status: ProviderAttemptStatus::Ok,
                http_status: Some(200),
                candidates_count: 1,
                from_cache: false,
                elapsed_ms: 10,
                error_detail: None,
                attempted_at: "2026-12-25T00:00:00Z".to_string(),
            }],
            coverage: crate::models::CoverageStatus::Complete,
            version_search_status: "NOT_FOUND".to_string(),
            recovered_title_from_id: None,
            skipped_required_reasons: Vec::new(),
        };

        let out = resolve_entity_and_versions("run:1", &norm, &bundle);
        assert_eq!(out.versions.len(), 1, "arXiv and 10.48550/arxiv.* must merge into 1 single PREPRINT");
        assert_eq!(out.cited_version_id.as_deref(), Some("arxiv:2406.00837"));
        assert_eq!(out.formal_version_id, None, "10.48550/arxiv.* must NEVER trigger formal upgrade");
    }

    #[test]
    fn test_monaghan_1992_vs_2005_distinct_formal_reviews_never_flagged_as_duplicates() {
        let bib = r#"
@article{monaghan1992smoothed,
  title={Smoothed particle hydrodynamics},
  author={Monaghan, Joe J},
  journal={Annual Review of Astronomy and Astrophysics},
  volume={30},
  pages={543--574},
  year={1992}
}
@article{monaghan2005smoothed,
  title={Smoothed particle hydrodynamics},
  author={Monaghan, Joe J},
  journal={Reports on Progress in Physics},
  volume={68},
  number={8},
  pages={1703--1759},
  year={2005}
}
"#;
        let ing = parse_bibtex_bytes(bib.as_bytes(), Some("UTF-8")).unwrap();
        let pairs: Vec<_> = ing
            .entries
            .into_iter()
            .map(|pe| {
                let nd = normalize_parsed_entry(&pe);
                (pe, nd)
            })
            .collect();
        let (groups, _) = crate::normalize::detect_local_duplicates("run_monaghan", &pairs);
        assert!(
            groups.is_empty(),
            "Monaghan 1992 (ARAA) and Monaghan 2005 (Rep. Prog. Phys.) are distinct papers and MUST NOT be grouped as duplicates! got: {:?}",
            groups
        );
    }
}
