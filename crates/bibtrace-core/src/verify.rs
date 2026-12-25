use crate::models::{
    AuthorDiffItem, AuthorName, CandidateVersion, FieldComparison, FieldSeverity, FieldStatus,
    ResourceCategory, SourceRole,
};
use crate::normalize::{
    authors_compatible, canonical_title_for_match, decode_html_entities, extract_base_arxiv_id,
    extract_four_digit_year, fold_latin_diacritics, is_pod_or_facsimile_reprint_publisher,
    isbns_equivalent, normalize_doi_str, normalize_edition_number, normalize_name_token,
    normalize_pages, strip_book_series_descriptors, strip_publisher_inline_tags,
    title_numbers_compatible, title_similarity, titles_match_with_optional_subtitle,
    NormalizedEntryData,
};
use crate::providers::infer_venue_track;
use std::collections::BTreeMap;

pub struct FieldVerificationSummary {
    pub fields: Vec<FieldComparison>,
    pub missing_core: Vec<String>,
    pub missing_optional: Vec<String>,
    pub partial_fields: Vec<String>,
    pub incorrect_fields: Vec<String>,
    pub disputed_fields: Vec<String>,
    pub unknown_fields: Vec<String>,
}

/// Evaluates completeness and field-level accuracy strictly against `cited_version`,
/// listing `preferred_version` differences separately without marking valid older versions wrong (Sec 6.1).
pub fn verify_entry_fields(
    raw_fields: &BTreeMap<String, String>,
    norm: &NormalizedEntryData,
    cited_version: Option<&CandidateVersion>,
    preferred_version: Option<&CandidateVersion>,
    disputed_source_fields: &BTreeMap<String, Vec<(String, String, SourceRole)>>,
    recovered_title_from_id: bool,
    custom_required_fields: Option<&[String]>,
) -> FieldVerificationSummary {
    let mut fields = Vec::new();
    let mut missing_core = Vec::new();
    let mut missing_optional = Vec::new();
    let mut partial_fields = Vec::new();
    let mut incorrect_fields = Vec::new();
    let mut disputed_fields = Vec::new();
    let mut unknown_fields = Vec::new();

    // 1. Completeness rules:
    //    - If user explicitly configured `custom_required_fields` on Start Page, ONLY user-selected
    //      fields are checked for missingness (unchecked missing fields NEVER trigger errors or optional clutter!).
    //    - If `custom_required_fields` is `None`, use classic per-category defaults (preserving A01–A26).
    let (core_required_vec, optional_candidates_vec): (Vec<String>, Vec<String>) =
        if let Some(user_reqs) = custom_required_fields {
            let mut mapped = Vec::new();
            for rf in user_reqs {
                let key = match rf.as_str() {
                    "venue" => match norm.resource_category {
                        ResourceCategory::ConferencePaper => Some("booktitle"),
                        ResourceCategory::BookChapter => {
                            // `@inbook` often cites pages/chapter of a single monograph (`title` = book name, no `booktitle`)!
                            let is_inbook_without_bt = norm
                                .normalized_fields
                                .get("_entry_type")
                                .map(|s| s == "inbook")
                                .unwrap_or(false)
                                && !raw_fields.contains_key("booktitle");
                            if is_inbook_without_bt {
                                None
                            } else {
                                Some("booktitle")
                            }
                        }
                        ResourceCategory::JournalPaper => Some("journal"),
                        // Preprints (`@unpublished`, `@techreport`, `@misc`, arXiv/SSRN) and Books (`@book`, `@phdthesis`)
                        // NEVER force `eprint` or `publisher` when the user only checked `"venue"`!
                        ResourceCategory::Preprint | ResourceCategory::Book | _ => None,
                    },
                    "pages" => {
                        if matches!(
                            norm.resource_category,
                            ResourceCategory::ConferencePaper
                                | ResourceCategory::JournalPaper
                                | ResourceCategory::BookChapter
                        ) {
                            Some("pages")
                        } else {
                            None
                        }
                    }
                    "volume" | "number" => {
                        if norm.resource_category == ResourceCategory::JournalPaper {
                            Some(rf.as_str())
                        } else {
                            None
                        }
                    }
                    other => Some(other),
                };
                if let Some(k) = key {
                    if !mapped.iter().any(|x| x == k) {
                        mapped.push(k.to_string());
                    }
                }
            }
            (mapped, Vec::new())
        } else {
            let (c, o): (&[&str], &[&str]) = match norm.resource_category {
                ResourceCategory::ConferencePaper => (
                    &["title", "author", "year", "booktitle"],
                    &["doi", "pages", "publisher", "url"],
                ),
                ResourceCategory::JournalPaper => (
                    &["title", "author", "year", "journal"],
                    &["doi", "volume", "number", "pages"],
                ),
                ResourceCategory::Preprint => (&["title", "author", "year", "eprint"], &["url"]),
                ResourceCategory::Book | ResourceCategory::BookChapter => (
                    &["title", "author", "year", "publisher"],
                    &["isbn", "doi", "pages", "volume"],
                ),
                _ => (&["title"], &["url", "doi"]),
            };
            (
                c.iter().map(|s| (*s).to_string()).collect(),
                o.iter().map(|s| (*s).to_string()).collect(),
            )
        };

    // Check required fields first
    for cf_s in &core_required_vec {
        let cf = cf_s.as_str();
        if !has_equivalent_field_input(cf, raw_fields, norm, recovered_title_from_id) {
            if cf == "author"
                && (raw_fields.contains_key("editor")
                    || cited_version
                        .map(|c| c.authors.is_empty() && c.editors.is_empty())
                        .unwrap_or(false))
            {
                continue;
            }
            if cf == "pages" && has_article_number_input(raw_fields, cited_version) {
                continue;
            }
            if cf == "doi"
                && custom_required_fields.is_some()
                && cited_version.and_then(|c| c.doi.as_ref()).is_none()
            {
                // If an older book/workshop genuinely has no registered DOI anywhere, don't penalize
                continue;
            }
            if cf == "publisher"
                && norm.resource_category == ResourceCategory::BookChapter
                && raw_fields.contains_key("booktitle")
            {
                continue;
            }

            let ref_val = cited_version.and_then(|cv| get_candidate_field(cv, cf));
            let pref_val = preferred_version.and_then(|pv| get_candidate_field(pv, cf));
            let ev_ids = cited_version
                .map(|cv| cv.evidence_ids.clone())
                .unwrap_or_default();

            missing_core.push(cf.to_string());
            fields.push(FieldComparison {
                field: cf.to_string(),
                raw: None,
                normalized: None,
                reference_value: ref_val.clone(),
                preferred_value: pref_val,
                status: FieldStatus::MissingCore,
                severity: FieldSeverity::Warning,
                author_diffs: Vec::new(),
                evidence_ids: ev_ids,
                reason: format!("缺少要求完整的必填字段 `{}`。", cf),
                suggestion: ref_val,
            });
        }
    }

    // 2. Compare present fields against `cited_version` (and show `preferred_version` alongside)
    let ordered_fields = [
        "title",
        "author",
        "editor",
        "year",
        "booktitle",
        "journal",
        "doi",
        "isbn",
        "edition",
        "eprint",
        "pages",
        "volume",
        "number",
        "publisher",
        "url",
    ];

    for fname in ordered_fields {
        if missing_core.iter().any(|m| m == fname) {
            continue;
        }
        let raw_opt = raw_fields.get(fname).cloned();
        let norm_opt = norm.normalized_fields.get(fname).cloned();

        // Check if field is missing in input
        if raw_opt.is_none() {
            if optional_candidates_vec.iter().any(|o| o == fname) {
                if fname == "pages" && has_article_number_input(raw_fields, cited_version) {
                    continue; // Pages and article_number are substitutable (Sec 6.1, A07)!
                }
                if let Some(cv) = cited_version {
                    if let Some(confirmed_val) = get_candidate_field(cv, fname) {
                        if !confirmed_val.is_empty() {
                            missing_optional.push(fname.to_string());
                            fields.push(FieldComparison {
                                field: fname.to_string(),
                                raw: None,
                                normalized: None,
                                reference_value: Some(confirmed_val.clone()),
                                preferred_value: preferred_version
                                    .and_then(|pv| get_candidate_field(pv, fname)),
                                status: FieldStatus::MissingOptional,
                                severity: FieldSeverity::Info,
                                author_diffs: Vec::new(),
                                evidence_ids: cv.evidence_ids.clone(),
                                reason: format!("已核实版本存在可选字段 `{}`，建议补充。", fname),
                                suggestion: Some(confirmed_val),
                            });
                        }
                    }
                }
            }
            continue;
        }

        let raw_val = raw_opt.unwrap_or_default();
        let norm_val = norm_opt.unwrap_or_else(|| raw_val.clone());

        let Some(cv) = cited_version else {
            unknown_fields.push(fname.to_string());
            fields.push(FieldComparison {
                field: fname.to_string(),
                raw: Some(raw_val),
                normalized: Some(norm_val),
                reference_value: None,
                preferred_value: None,
                status: FieldStatus::Unknown,
                severity: FieldSeverity::None,
                author_diffs: Vec::new(),
                evidence_ids: Vec::new(),
                reason: "尚未锁定所引文献版本，该字段未能核对。".to_string(),
                suggestion: None,
            });
            continue;
        };

        let pref_val = preferred_version.and_then(|pv| get_candidate_field(pv, fname));

        // Check if this field is openly DISPUTED across equal-tier authoritative sources (Sec 8.3 / A06!)
        if let Some(dispute_obs) = disputed_source_fields.get(fname) {
            let direct_distinct: std::collections::BTreeSet<&str> = dispute_obs
                .iter()
                .filter(|(_, _, r)| *r == SourceRole::Direct)
                .map(|(v, _, _)| v.as_str())
                .collect();
            let has_single_direct_winner = direct_distinct.len() == 1;
            if !has_single_direct_winner && dispute_obs.len() >= 2 {
                let both_display = dispute_obs
                    .iter()
                    .map(|(v, _, _)| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" vs ");
                let ev_ids: Vec<String> = dispute_obs.iter().map(|(_, eid, _)| eid.clone()).collect();
                disputed_fields.push(fname.to_string());
                fields.push(FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val),
                    normalized: Some(norm_val),
                    reference_value: Some(both_display),
                    preferred_value: None,
                    status: FieldStatus::Disputed,
                    severity: FieldSeverity::Warning,
                    author_diffs: Vec::new(),
                    evidence_ids: ev_ids,
                    reason: "多个同级权威来源记录冲突且无勘误说明，争议字段推荐值留空，请人工选择。".to_string(),
                    suggestion: None,
                });
                continue;
            }
        }

        let cmp = compare_single_field(fname, &raw_val, &norm_val, norm, cv, pref_val);
        match cmp.status {
            FieldStatus::Incorrect => incorrect_fields.push(fname.to_string()),
            FieldStatus::Partial => partial_fields.push(fname.to_string()),
            FieldStatus::Disputed => disputed_fields.push(fname.to_string()),
            FieldStatus::Unknown => unknown_fields.push(fname.to_string()),
            _ => {}
        }
        fields.push(cmp);
    }

    FieldVerificationSummary {
        fields,
        missing_core,
        missing_optional,
        partial_fields,
        incorrect_fields,
        disputed_fields,
        unknown_fields,
    }
}

fn has_equivalent_field_input(
    core_field: &str,
    raw_fields: &BTreeMap<String, String>,
    norm: &NormalizedEntryData,
    recovered_title_from_id: bool,
) -> bool {
    match core_field {
        "title" => {
            !recovered_title_from_id
                && raw_fields
                    .get("title")
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
        }
        "eprint" => norm.extracted_ids.arxiv_id.is_some()
            || raw_fields
                .get("journal")
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false),
        "doi" => norm.extracted_ids.doi.is_some(),
        "url" => !norm.extracted_ids.urls.is_empty() || raw_fields.contains_key("url"),
        "year" => raw_fields
            .get("year")
            .or_else(|| raw_fields.get("date"))
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        "journal" => raw_fields
            .get("journal")
            .or_else(|| raw_fields.get("journaltitle"))
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        "booktitle" => raw_fields
            .get("booktitle")
            .or_else(|| raw_fields.get("journal"))
            .or_else(|| raw_fields.get("journaltitle"))
            .or_else(|| raw_fields.get("school"))
            .or_else(|| raw_fields.get("institution"))
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        _ => raw_fields
            .get(core_field)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
    }
}

fn has_article_number_input(
    raw_fields: &BTreeMap<String, String>,
    cited_version: Option<&CandidateVersion>,
) -> bool {
    if raw_fields.contains_key("articleno")
        || raw_fields.contains_key("article-number")
        || raw_fields.contains_key("eid")
    {
        return true;
    }
    cited_version
        .and_then(|cv| cv.article_number.as_ref())
        .map(|an| !an.is_empty())
        .unwrap_or(false)
}

fn get_candidate_field(cv: &CandidateVersion, field: &str) -> Option<String> {
    match field {
        "title" => Some(cv.title.clone()),
        "author" => {
            let list = if !cv.authors.is_empty() {
                &cv.authors
            } else {
                &cv.editors
            };
            if list.is_empty() {
                None
            } else {
                Some(format_authors_list(list))
            }
        }
        "editor" => {
            let list = if !cv.editors.is_empty() {
                &cv.editors
            } else {
                &cv.authors
            };
            if list.is_empty() {
                None
            } else {
                Some(format_authors_list(list))
            }
        }
        "year" => cv.year.map(|y| y.to_string()),
        "booktitle" | "journal" => cv.venue.clone(),
        "doi" => cv.doi.clone(),
        "isbn" => cv.isbn.clone(),
        "eprint" => cv.arxiv_id.clone(),
        "pages" => cv.pages.clone().or_else(|| cv.article_number.clone()),
        "volume" => cv.volume.clone(),
        "number" => cv.number.clone(),
        "publisher" => cv.publisher.clone(),
        "url" => cv.canonical_url.clone(),
        _ => None,
    }
}

fn format_authors_list(list: &[AuthorName]) -> String {
    list.iter()
        .map(|a| {
            if a.given.is_empty() {
                a.family.clone()
            } else {
                format!("{}, {}", a.family, a.given)
            }
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

fn compare_single_field(
    fname: &str,
    raw_val: &str,
    norm_val: &str,
    norm: &NormalizedEntryData,
    cv: &CandidateVersion,
    pref_val: Option<String>,
) -> FieldComparison {
    // Special structural alignment for `@incollection` / `@inbook` (`BookChapter`) when matched to
    // a parent whole-book monograph record (`BOOK_FORMAL`, which has `venue: None` and `cv.title == parent_booktitle`):
    let is_chapter_against_parent_book =
        norm.resource_category == ResourceCategory::BookChapter && cv.version_type == "BOOK_FORMAL";
    let ref_opt = if is_chapter_against_parent_book && fname == "booktitle" && cv.venue.is_none() {
        Some(cv.title.clone())
    } else {
        get_candidate_field(cv, fname)
    };
    let pref_val = if is_chapter_against_parent_book && fname == "booktitle" && pref_val.is_none() {
        Some(cv.title.clone())
    } else {
        pref_val
    };

    if is_chapter_against_parent_book && fname == "title" {
        if let Some(bt) = norm.normalized_fields.get("booktitle") {
            if title_similarity(bt, &cv.title) >= 0.86 {
                return FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(format!("{} (母书: {})", norm_val, cv.title)),
                    preferred_value: Some(norm_val.to_string()),
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::Info,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "已核实所属母书专著馆藏记录（整书源未拆分单章条目，章节标题按母书归属核验兼容）。".to_string(),
                    suggestion: None,
                };
            }
        }
    }

    // Special case: `eprint` field!
    // 1. Academic publishers (Wiley, SIAM, T&F, AIP, Royal Society, JSTOR) frequently export a PDF URL into `eprint = {https://.../doi/pdf/...}`;
    // 2. Authors frequently write `eprint = {arXiv:2106.09685v2}` or retain the preprint `eprint` alongside formal journal metadata!
    if fname == "eprint" {
        let lower_e = norm_val.trim().to_ascii_lowercase();
        if lower_e.starts_with("http://") || lower_e.starts_with("https://") {
            let ref_u = cv.canonical_url.as_deref().unwrap_or("");
            if urls_compatible(norm_val, ref_u, norm, cv) {
                return FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: cv.canonical_url.clone().or_else(|| cv.doi.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "出版商导出附带的电子全文/PDF 辅助链接（eprint），核验等价兼容。".to_string(),
                    suggestion: None,
                };
            }
        }
        if let Some(in_ax) = extract_base_arxiv_id(raw_val).or_else(|| extract_base_arxiv_id(norm_val)) {
            if let Some(ref_ax) = &cv.arxiv_id {
                let ref_base = extract_base_arxiv_id(ref_ax).unwrap_or_else(|| ref_ax.clone());
                if in_ax.eq_ignore_ascii_case(&ref_base) {
                    let exact = norm_val.trim().eq_ignore_ascii_case(ref_ax.trim());
                    return FieldComparison {
                        field: fname.to_string(),
                        raw: Some(raw_val.to_string()),
                        normalized: Some(in_ax),
                        reference_value: Some(ref_ax.clone()),
                        preferred_value: pref_val,
                        status: if exact {
                            FieldStatus::Match
                        } else {
                            FieldStatus::Equivalent
                        },
                        severity: FieldSeverity::None,
                        author_diffs: Vec::new(),
                        evidence_ids: cv.evidence_ids.clone(),
                        reason: "arXiv 预印本编号一致。".to_string(),
                        suggestion: None,
                    };
                }
            } else if cv.version_type != "PREPRINT" {
                return FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_ax.clone()),
                    reference_value: Some(format!("arXiv:{} (关联预印本)", in_ax)),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::Info,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "保留了该正式论文关联的预印本编号（eprint），核验兼容。".to_string(),
                    suggestion: None,
                };
            }
        }
    }

    // Special case: `url` field containing a valid auxiliary arXiv URL or valid scholarly publisher landing page!
    if fname == "url" {
        if let Some(ref_u) = &ref_opt {
            if urls_compatible(norm_val, ref_u, norm, cv) {
                let exact = norm_val.trim_end_matches('/').eq_ignore_ascii_case(ref_u.trim_end_matches('/'));
                return FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_u.clone()),
                    preferred_value: pref_val,
                    status: if exact {
                        FieldStatus::Match
                    } else {
                        FieldStatus::Equivalent
                    },
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: if exact {
                        "链接与官方记录完全一致。".to_string()
                    } else {
                        "指向同一文献的合法出版商落地页或预印本辅助链接，核验兼容。".to_string()
                    },
                    suggestion: None,
                };
            }
        }
    }

    // If source evidence does not provide this field at all -> `UNKNOWN`, NEVER mark wrong! (Sec 6.1)
    let Some(ref_val) = ref_opt else {
        // Exception: user supplied a formal/wrong DOI while cited version has no DOI or another ID
        if fname == "doi" {
            if let Some(input_doi) = normalize_doi_str(raw_val) {
                if cv.version_type == "PREPRINT"
                    && cv
                        .arxiv_id
                        .as_ref()
                        .map(|ax| input_doi == format!("10.48550/arxiv.{}", ax.to_lowercase()))
                        .unwrap_or(false)
                {
                    return FieldComparison {
                        field: fname.to_string(),
                        raw: Some(raw_val.to_string()),
                        normalized: Some(input_doi.clone()),
                        reference_value: Some(input_doi),
                        preferred_value: pref_val,
                        status: FieldStatus::Equivalent,
                        severity: FieldSeverity::None,
                        author_diffs: Vec::new(),
                        evidence_ids: cv.evidence_ids.clone(),
                        reason: "arXiv 官方 DataCite 预印本登记 DOI 匹配。".to_string(),
                        suggestion: None,
                    };
                }
            }
        }
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: None,
            preferred_value: pref_val,
            status: FieldStatus::Unknown,
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: "已核验来源未提供该字段值，无法据此判错。".to_string(),
            suggestion: None,
        };
    };

    match fname {
        "title" => {
            let clean_ref = strip_publisher_inline_tags(&ref_val);
            let sim = title_similarity(norm_val, &clean_ref);
            let nums_same = title_numbers_compatible(norm_val, &clean_ref);
            let canon_equal =
                canonical_title_for_match(norm_val) == canonical_title_for_match(&clean_ref);
            let series_stripped_equal = canonical_title_for_match(&strip_book_series_descriptors(norm_val))
                == canonical_title_for_match(&strip_book_series_descriptors(&clean_ref));
            if norm_val.eq_ignore_ascii_case(&clean_ref) && nums_same {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(clean_ref),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "标题完全匹配。".to_string(),
                    suggestion: None,
                }
            } else if (canon_equal || series_stripped_equal || sim >= 0.96) && nums_same {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(clean_ref),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "标题仅存在标点符号、丛书卷号尾缀、排版标记或大小写差异，内容完全等价。".to_string(),
                    suggestion: None,
                }
            } else if titles_match_with_optional_subtitle(norm_val, &clean_ref) {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(clean_ref),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "主标题完全一致（数据库记录省略了冒号后的副标题，经作者与年份核实为同一文献）。".to_string(),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(clean_ref.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "标题存在拼写、副标题差异或关键数字不符。".to_string(),
                    suggestion: Some(clean_ref),
                }
            }
        }
        "author" | "editor" => {
            let in_list = if fname == "editor" && !norm.editors.is_empty() {
                &norm.editors
            } else {
                &norm.authors
            };
            let ref_list = if fname == "editor" && !cv.editors.is_empty() {
                &cv.editors
            } else if !cv.authors.is_empty() {
                &cv.authors
            } else {
                &cv.editors
            };
            let mut cmp = compare_authors_detailed(
                raw_val,
                norm_val,
                in_list,
                ref_list,
                &ref_val,
                pref_val,
                &cv.evidence_ids,
            );
            cmp.field = fname.to_string();
            cmp
        }
        "year" => {
            let input_y = norm_val.parse::<i32>().ok();
            let ref_y = cv.year;
            let is_book_work = matches!(
                norm.resource_category,
                ResourceCategory::Book | ResourceCategory::BookChapter
            ) || matches!(
                cv.version_type.as_str(),
                "BOOK_FORMAL" | "BOOK_CHAPTER_FORMAL"
            );
            let matches_alt_year = input_y
                .map(|iy| cv.alt_years.contains(&iy))
                .unwrap_or(false);
            let matches_book_near_year = is_book_work
                && input_y
                    .map(|iy| {
                        ref_y.map(|ry| (iy - ry).abs() <= 1).unwrap_or(false)
                            || cv.alt_years.iter().any(|&ay| (iy - ay).abs() <= 1)
                    })
                    .unwrap_or(false);

            // Universal Work-Edition Timeline check for Books (`@book` / `@inbook` / `@incollection`):
            // 1. Multi-edition timeline span (`earliest_known_year - 1 <= iy <= latest_known_year + 1`)
            // 2. Historical / earlier print edition cited while catalog record is a modern POD facsimile reprint
            //    or retro-digitized e-book (`1450 <= iy <= max_known_y` when `is_pod` or `online` or `min_known_y >= 2000 && iy < 1998`)
            let is_valid_book_timeline_or_reprint = if is_book_work {
                if let Some(iy) = input_y {
                    let mut all_y = cv.alt_years.clone();
                    if let Some(ry) = ref_y {
                        if !all_y.contains(&ry) {
                            all_y.push(ry);
                        }
                    }
                    let min_y = all_y.iter().copied().min();
                    let max_y = all_y.iter().copied().max();
                    let is_pod_record = cv
                        .publisher
                        .as_deref()
                        .map(is_pod_or_facsimile_reprint_publisher)
                        .unwrap_or(false)
                        || (!cv.alt_publishers.is_empty()
                            && cv
                                .alt_publishers
                                .iter()
                                .all(|p| is_pod_or_facsimile_reprint_publisher(p)));
                    let in_multi_edition_span = match (min_y, max_y) {
                        (Some(mn), Some(mx)) if mx > mn => iy >= mn - 1 && iy <= mx + 1,
                        _ => false,
                    };
                    let is_earlier_print_vs_modern_reprint = match (min_y, max_y) {
                        (Some(mn), Some(mx)) => {
                            (1450..=mx).contains(&iy)
                                && (is_pod_record
                                    || cv.date_type.as_deref() == Some("online")
                                    || (iy < 1998 && mn >= 2000))
                        }
                        _ => false,
                    };
                    in_multi_edition_span || is_earlier_print_vs_modern_reprint
                } else {
                    false
                }
            } else {
                false
            };

            if input_y == ref_y {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "出版/提交年份与所引版本证据一致。".to_string(),
                    suggestion: None,
                }
            } else if matches_alt_year || matches_book_near_year {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(norm_val.to_string()),
                    preferred_value: pref_val,
                    status: if matches_alt_year && is_book_work {
                        FieldStatus::Match
                    } else {
                        FieldStatus::Equivalent
                    },
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: if is_book_work {
                        format!(
                            "所引版次年份 ({}) 在该著作已核实的历史出版/重印版次记录中验证通过（其他版次参考: {}）。",
                            norm_val, ref_val
                        )
                    } else {
                        format!(
                            "输入年份 ({}) 与该文献在线首发/印刷排期双轨记录 ({}) 一致。",
                            norm_val, ref_val
                        )
                    },
                    suggestion: None,
                }
            } else if is_valid_book_timeline_or_reprint {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(format!("{} (馆藏重印/数字化版次: {})", norm_val, ref_val)),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::Info,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!(
                        "著作已核实存在：所引为早先原版/历史印刷版次年份 ({})，检索记录 ({}) 为后续重印本或电子化回溯版次，核验等价兼容。",
                        norm_val, ref_val
                    ),
                    suggestion: None,
                }
            } else if is_explainable_venue_date_offset(input_y, ref_y, cv, norm) {
                // Sec 2.2 / 6.1 / A16: CSCW / PACMHCI / PVLDB / Online-first vs Issue/Presentation year offset!
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::Info,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!(
                        "输入年份 ({}) 与期刊卷期登记年 ({}) 相差 1 年，符合会议展示年/在线首发年与期刊出版年语义差异（如 CSCW/PACMHCI、PVLDB 或 Online-First）。",
                        norm_val, ref_val
                    ),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("年份 `{}` 与所引版本核实年份 `{}` 不符。", norm_val, ref_val),
                    suggestion: Some(ref_val),
                }
            }
        }
        "doi" => {
            let in_doi = normalize_doi_str(raw_val).unwrap_or_else(|| norm_val.to_lowercase());
            let ref_doi = normalize_doi_str(&ref_val).unwrap_or_else(|| ref_val.to_lowercase());
            if in_doi == ref_doi {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_doi),
                    reference_value: Some(ref_doi),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "DOI 与官方登记一致。".to_string(),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_doi),
                    reference_value: Some(ref_doi.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("输入 DOI 与所引文献真实 DOI `{}` 不符。", ref_doi),
                    suggestion: Some(ref_doi),
                }
            }
        }
        "booktitle" | "journal" => compare_venue_and_track(
            fname,
            raw_val,
            norm_val,
            &ref_val,
            cv,
            pref_val,
        ),
        "pages" => {
            let in_p = normalize_pages(raw_val);
            let ref_p = normalize_pages(&ref_val);
            let expanded_in = expand_elided_page_range(&in_p);
            let expanded_ref = expand_elided_page_range(&ref_p);
            let matches_art_no = cv
                .article_number
                .as_ref()
                .map(|an| {
                    let clean_an = normalize_pages(an);
                    in_p.eq_ignore_ascii_case(&clean_an)
                        || in_p.starts_with(&format!("{}:", clean_an))
                        || in_p.starts_with(&format!("{}-", clean_an))
                })
                .unwrap_or(false);
            let is_first_page_only = !in_p.is_empty()
                && !in_p.contains('-')
                && expanded_ref
                    .split('-')
                    .next()
                    .map(|start| start.eq_ignore_ascii_case(&in_p))
                    .unwrap_or(false)
                && expanded_ref.contains('-');

            // Electronic article number embedded in official DOI suffix (e.g. `pages = {e1002442}` vs DOI `10.1371/journal.pcbi.1002442`
            // or `pages = {104555}` vs DOI `10.1016/j.neubiorev.2022.104555` when PubMed/OpenAlex stored `1-14`)!
            let matches_doi_article_id = if !in_p.contains('-') {
                let clean_art = in_p.trim_start_matches(['e', 'E']);
                clean_art.len() >= 4
                    && clean_art.chars().all(|c| c.is_ascii_digit())
                    && cv
                        .doi
                        .as_deref()
                        .map(|d| {
                            let dl = d.to_ascii_lowercase();
                            dl.ends_with(&format!(".{}", clean_art))
                                || dl.ends_with(&format!("/{}", clean_art))
                                || dl.ends_with(&format!("-{}", clean_art))
                                || dl.contains(&format!("-{}-", clean_art))
                        })
                        .unwrap_or(false)
            } else {
                false
            };

            if in_p.eq_ignore_ascii_case(&ref_p) {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_p),
                    reference_value: Some(ref_p),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "页码/文章号与出版记录一致。".to_string(),
                    suggestion: None,
                }
            } else if expanded_in.eq_ignore_ascii_case(&expanded_ref)
                || matches_art_no
                || matches_doi_article_id
            {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_p),
                    reference_value: Some(ref_p),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "页码简写/电子文章号与出版记录等价一致。".to_string(),
                    suggestion: None,
                }
            } else if is_first_page_only {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_p),
                    reference_value: Some(ref_p.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!(
                        "仅标注起始页码（符合 APS/物理等单起始页学术引用惯例；完整页码范围为 `{}`）。",
                        ref_p
                    ),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(in_p),
                    reference_value: Some(ref_p.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("页码 `{}` 与出版记录 `{}` 不一致。", norm_val, ref_p),
                    suggestion: Some(ref_p),
                }
            }
        }
        "volume" | "number" => compare_volume_or_issue(fname, raw_val, norm_val, &ref_val, cv, pref_val),
        "publisher" => compare_publisher_field(fname, raw_val, norm_val, &ref_val, norm, cv, pref_val),
        "isbn" => {
            if isbns_equivalent(raw_val, &ref_val) {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "ISBN（含 10/13 位校验换算）一致。".to_string(),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("ISBN `{}` 与登记记录 `{}` 不符。", norm_val, ref_val),
                    suggestion: Some(ref_val),
                }
            }
        }
        "edition" => {
            let eq = match (normalize_edition_number(raw_val), normalize_edition_number(&ref_val)) {
                (Some(a), Some(b)) => a == b,
                _ => norm_val.eq_ignore_ascii_case(&ref_val),
            };
            if eq {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "图书版次一致。".to_string(),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("版次 `{}` 与记录 `{}` 不符。", norm_val, ref_val),
                    suggestion: Some(ref_val),
                }
            }
        }
        _ => {
            if norm_val.eq_ignore_ascii_case(&ref_val) {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "字段值一致。".to_string(),
                    suggestion: None,
                }
            } else if title_similarity(norm_val, &ref_val) >= 0.85 {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "缩写或格式等价。".to_string(),
                    suggestion: None,
                }
            } else {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(ref_val.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("字段 `{}` 值与证据记录 `{}` 不符。", fname, ref_val),
                    suggestion: Some(ref_val),
                }
            }
        }
    }
}

/// Per-person author sequence comparator handling `and others` truncation (`PARTIAL`),
/// initial abbreviations (`EQUIVALENT`), diacritic equivalence (`EQUIVALENT`),
/// author order swaps (`INCORRECT`), missing authors (`INCORRECT`), and extra authors (`INCORRECT`) (A08).
fn compare_authors_detailed(
    raw_val: &str,
    norm_val: &str,
    in_authors: &[AuthorName],
    ref_authors: &[AuthorName],
    ref_display: &str,
    pref_val: Option<String>,
    ev_ids: &[String],
) -> FieldComparison {
    let has_et_al = in_authors.iter().any(|a| a.is_others)
        || raw_val.to_ascii_lowercase().contains("et al");
    let real_in: Vec<&AuthorName> = in_authors.iter().filter(|a| !a.is_others).collect();
    let real_ref: Vec<&AuthorName> = ref_authors.iter().filter(|a| !a.is_others).collect();

    let mut diffs = Vec::new();
    let mut any_order_swap = false;
    let mut any_mismatch = false;
    let mut any_initial_only = false;
    let mut any_accent_equiv = false;

    let max_len = real_in.len().max(real_ref.len());
    for pos in 0..max_len {
        match (real_in.get(pos), real_ref.get(pos)) {
            (Some(ia), Some(ra)) => {
                if authors_compatible(ia, ra) {
                    let in_giv = normalize_name_token(&ia.given);
                    let ref_giv = normalize_name_token(&ra.given);
                    let is_initial_abbrev = in_giv != ref_giv
                        && ((!in_giv.is_empty()
                            && in_giv
                                .split_whitespace()
                                .all(|tok| tok.chars().count() == 1))
                            || (!ref_giv.is_empty()
                                && ref_giv
                                    .split_whitespace()
                                    .all(|tok| tok.chars().count() == 1)));
                    let kind = if ia.raw == ra.raw {
                        "MATCH"
                    } else if is_initial_abbrev {
                        any_initial_only = true;
                        "INITIAL_COMPATIBLE"
                    } else {
                        if ia.family != ra.family || ia.given != ra.given {
                            any_accent_equiv = true;
                        }
                        "EQUIVALENT"
                    };
                    diffs.push(AuthorDiffItem {
                        position: pos + 1,
                        input_author: Some(ia.raw.clone()),
                        reference_author: Some(ra.raw.clone()),
                        diff_kind: kind.to_string(),
                    });
                } else {
                    // Check if `ia` appears at a DIFFERENT position in `real_ref` (order swap!)
                    let exists_elsewhere = real_ref.iter().any(|other| authors_compatible(ia, other));
                    if exists_elsewhere {
                        any_order_swap = true;
                        diffs.push(AuthorDiffItem {
                            position: pos + 1,
                            input_author: Some(ia.raw.clone()),
                            reference_author: Some(ra.raw.clone()),
                            diff_kind: "ORDER_SWAP".to_string(),
                        });
                    } else {
                        any_mismatch = true;
                        diffs.push(AuthorDiffItem {
                            position: pos + 1,
                            input_author: Some(ia.raw.clone()),
                            reference_author: Some(ra.raw.clone()),
                            diff_kind: "MISMATCH".to_string(),
                        });
                    }
                }
            }
            (None, Some(ra)) => {
                diffs.push(AuthorDiffItem {
                    position: pos + 1,
                    input_author: if has_et_al {
                        Some("and others".to_string())
                    } else {
                        None
                    },
                    reference_author: Some(ra.raw.clone()),
                    diff_kind: if has_et_al {
                        "TRUNCATED_ET_AL".to_string()
                    } else {
                        "MISSING_AUTHOR".to_string()
                    },
                });
            }
            (Some(ia), None) => {
                any_mismatch = true;
                diffs.push(AuthorDiffItem {
                    position: pos + 1,
                    input_author: Some(ia.raw.clone()),
                    reference_author: None,
                    diff_kind: "EXTRA_AUTHOR".to_string(),
                });
            }
            (None, None) => {}
        }
    }

    let missing_without_et_al = !has_et_al && real_in.len() < real_ref.len();
    let extra_authors = real_in.len() > real_ref.len();

    if any_mismatch || any_order_swap || missing_without_et_al || extra_authors {
        let mut reasons = Vec::new();
        if any_order_swap {
            reasons.push("作者顺序互换/错位");
        }
        if missing_without_et_al {
            reasons.push("缺少合作作者（未使用 and others）");
        }
        if extra_authors {
            reasons.push("多出证据中不存在的作者");
        }
        if any_mismatch && !any_order_swap {
            reasons.push("作者姓名与证据不符");
        }
        FieldComparison {
            field: "author".to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_display.to_string()),
            preferred_value: pref_val,
            status: FieldStatus::Incorrect,
            severity: FieldSeverity::Error,
            author_diffs: diffs,
            evidence_ids: ev_ids.to_vec(),
            reason: reasons.join("；"),
            suggestion: Some(ref_display.to_string()),
        }
    } else if has_et_al && real_in.len() < real_ref.len() {
        FieldComparison {
            field: "author".to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_display.to_string()),
            preferred_value: pref_val,
            status: FieldStatus::Partial,
            severity: FieldSeverity::Warning,
            author_diffs: diffs,
            evidence_ids: ev_ids.to_vec(),
            reason: format!(
                "作者列表使用 `and others` 截断（仅列出 {}/{} 位作者），建议补全完整作者序列。",
                real_in.len(),
                real_ref.len()
            ),
            suggestion: Some(ref_display.to_string()),
        }
    } else if any_initial_only || any_accent_equiv {
        FieldComparison {
            field: "author".to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_display.to_string()),
            preferred_value: pref_val,
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::None,
            author_diffs: diffs,
            evidence_ids: ev_ids.to_vec(),
            reason: if any_initial_only {
                "作者姓氏与顺序一致，名字使用首字母缩写兼容。".to_string()
            } else {
                "作者姓名重音符号/LaTeX 转义规范化后完全等价。".to_string()
            },
            suggestion: None,
        }
    } else {
        FieldComparison {
            field: "author".to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_display.to_string()),
            preferred_value: pref_val,
            status: FieldStatus::Match,
            severity: FieldSeverity::None,
            author_diffs: diffs,
            evidence_ids: ev_ids.to_vec(),
            reason: "完整有序作者序列完全一致。".to_string(),
            suggestion: None,
        }
    }
}

/// Fine-grained venue & track comparator catching CHI Main vs Extended Abstracts (A02),
/// CVPR Main vs Workshop (A03), and ACL Findings vs Main (A16), never passing on mere acronym overlap!
fn compare_venue_and_track(
    fname: &str,
    raw_val: &str,
    norm_val: &str,
    ref_val: &str,
    cv: &CandidateVersion,
    pref_val: Option<String>,
) -> FieldComparison {
    let input_track = infer_venue_track(norm_val, None, None);
    let ref_track = cv
        .track
        .clone()
        .or_else(|| infer_venue_track(ref_val, cv.doi.as_deref(), cv.acl_id.as_deref()));

    // Track mismatch check (Main vs Extended Abstracts / Findings / Workshop / Demo)!
    if let (Some(it), Some(rt)) = (&input_track, &ref_track) {
        if it != rt {
            return FieldComparison {
                field: fname.to_string(),
                raw: Some(raw_val.to_string()),
                normalized: Some(norm_val.to_string()),
                reference_value: Some(ref_val.to_string()),
                preferred_value: pref_val,
                status: FieldStatus::Incorrect,
                severity: FieldSeverity::Error,
                author_diffs: Vec::new(),
                evidence_ids: cv.evidence_ids.clone(),
                reason: format!(
                    "出版容器/Track 错误：输入写为 `{}` ({})，官方出版记录实际为 `{}` ({})。",
                    it, norm_val, rt, ref_val
                ),
                suggestion: Some(ref_val.to_string()),
            };
        }
    }

    // Check venue family compatibility (e.g. "CVPR" <-> "IEEE/CVF Conference on Computer Vision and Pattern Recognition")
    if venues_equivalent(norm_val, ref_val) {
        let exact = norm_val.eq_ignore_ascii_case(ref_val);
        FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_val.to_string()),
            preferred_value: pref_val,
            status: if exact {
                FieldStatus::Match
            } else {
                FieldStatus::Equivalent
            },
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: if exact {
                "出版容器名称完全一致。".to_string()
            } else {
                "出版容器简称/全称及 Track 一致。".to_string()
            },
            suggestion: None,
        }
    } else {
        FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_val.to_string()),
            preferred_value: pref_val,
            status: FieldStatus::Incorrect,
            severity: FieldSeverity::Error,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!("出版物名称 `{}` 与核实容器 `{}` 不匹配。", norm_val, ref_val),
            suggestion: Some(ref_val.to_string()),
        }
    }
}

fn venues_equivalent(a: &str, b: &str) -> bool {
    let a_dec = decode_html_entities(a);
    let b_dec = decode_html_entities(b);
    if canonical_title_for_match(&a_dec) == canonical_title_for_match(&b_dec) {
        return true;
    }
    if title_similarity(&a_dec, &b_dec) >= 0.72 {
        return true;
    }
    if iso4_journal_abbrev_equivalent(&a_dec, &b_dec) {
        return true;
    }
    let al = fold_latin_diacritics(&a_dec).to_ascii_lowercase();
    let bl = fold_latin_diacritics(&b_dec).to_ascii_lowercase();

    let aliases: &[(&[&str], &[&str])] = &[
        (
            &["chi", "human factors in computing systems"],
            &["chi", "human factors in computing systems"],
        ),
        (
            &["cvpr", "computer vision and pattern recognition"],
            &["cvpr", "computer vision and pattern recognition"],
        ),
        (
            &["iccv", "international conference on computer vision"],
            &["iccv", "international conference on computer vision"],
        ),
        (
            &["eccv", "european conference on computer vision"],
            &["eccv", "european conference on computer vision"],
        ),
        (
            &["naacl", "north american chapter of the association for computational linguistics"],
            &["naacl", "north american chapter of the association for computational linguistics"],
        ),
        (
            &["emnlp", "empirical methods in natural language processing"],
            &["emnlp", "empirical methods in natural language processing"],
        ),
        (
            &["acl", "annual meeting of the association for computational linguistics"],
            &["acl", "annual meeting of the association for computational linguistics"],
        ),
        (
            &["neurips", "nips", "neural information processing systems"],
            &["neurips", "nips", "neural information processing systems"],
        ),
        (
            &["icml", "international conference on machine learning"],
            &["icml", "international conference on machine learning"],
        ),
        (
            &["iclr", "international conference on learning representations"],
            &["iclr", "international conference on learning representations"],
        ),
        (
            &["aaai", "association for the advancement of artificial intelligence"],
            &["aaai", "association for the advancement of artificial intelligence"],
        ),
        (
            &["ijcai", "international joint conference on artificial intelligence"],
            &["ijcai", "international joint conference on artificial intelligence"],
        ),
        (
            &["kdd", "knowledge discovery and data mining"],
            &["kdd", "knowledge discovery and data mining"],
        ),
        (
            &["sigir", "research and development in information retrieval"],
            &["sigir", "research and development in information retrieval"],
        ),
        (
            &["www", "world wide web", "the web conference"],
            &["www", "world wide web", "the web conference"],
        ),
        (
            &["pnas", "proceedings of the national academy of sciences"],
            &["pnas", "proceedings of the national academy of sciences"],
        ),
        (
            &["prl", "physical review letters"],
            &["prl", "physical review letters"],
        ),
        (
            &["jmlr", "journal of machine learning research"],
            &["jmlr", "journal of machine learning research"],
        ),
        (
            &["tpami", "pattern analysis and machine intelligence"],
            &["tpami", "pattern analysis and machine intelligence"],
        ),
        (
            &["cscw", "pacmhci", "human-computer interaction"],
            &["cscw", "pacmhci", "human-computer interaction"],
        ),
        (
            &["vldb", "pvldb", "very large data bases"],
            &["vldb", "pvldb", "very large data bases"],
        ),
        (
            &["nlp4convai", "natural language processing for conversational ai"],
            &["nlp4convai", "natural language processing for conversational ai"],
        ),
        (
            &["arxiv", "corr"],
            &["arxiv", "corr"],
        ),
        (
            &["biorxiv", "cold spring harbor"],
            &["biorxiv", "cold spring harbor"],
        ),
        (
            &["medrxiv"],
            &["medrxiv"],
        ),
        (
            &["ssrn"],
            &["ssrn"],
        ),
        (
            &["chemrxiv"],
            &["chemrxiv"],
        ),
        (
            &["research square"],
            &["research square"],
        ),
    ];

    for (grp1, grp2) in aliases {
        let hit_a = grp1.iter().any(|k| al.contains(k));
        let hit_b = grp2.iter().any(|k| bl.contains(k));
        if hit_a && hit_b {
            return true;
        }
    }
    false
}

/// Ordered-prefix ISO-4 journal abbreviation matcher across all scientific disciplines:
/// e.g. `Phys. Rev. E` <-> `Physical Review E`, `Neurosci. Biobehav. Rev.` <-> `Neuroscience & Biobehavioral Reviews`,
/// `Proc. Natl. Acad. Sci. U.S.A.` <-> `Proceedings of the National Academy of Sciences`.
fn iso4_journal_abbrev_equivalent(a: &str, b: &str) -> bool {
    let toks_a = extract_iso4_venue_tokens(a);
    let toks_b = extract_iso4_venue_tokens(b);
    if toks_a.len() < 2 || toks_a.len() != toks_b.len() {
        return false;
    }
    toks_a
        .iter()
        .zip(toks_b.iter())
        .all(|(ta, tb)| iso4_token_matches(ta, tb) || iso4_token_matches(tb, ta))
}

fn extract_iso4_venue_tokens(s: &str) -> Vec<String> {
    fold_latin_diacritics(s)
        .to_ascii_lowercase()
        .replace('&', " ")
        .replace("u.s.a.", " ")
        .replace("u.s.a", " ")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| {
            !t.is_empty()
                && !matches!(
                    *t,
                    "of" | "the"
                        | "in"
                        | "on"
                        | "for"
                        | "and"
                        | "a"
                        | "an"
                        | "to"
                        | "at"
                        | "by"
                        | "de"
                        | "la"
                        | "des"
                        | "der"
                        | "fur"
                        | "und"
                        | "usa"
                )
        })
        .map(|t| t.to_string())
        .collect()
}

fn iso4_token_matches(short_t: &str, full_t: &str) -> bool {
    if short_t == full_t {
        return true;
    }
    if short_t.len() < full_t.len() && full_t.starts_with(short_t) {
        // Single-letter series tokens (like `E` in `Phys. Rev. E` vs `Physical Review A`) only match if `full_t` is `Journal` (`j`) or exact match!
        if short_t.len() == 1 {
            return (short_t == "j" && full_t.starts_with("journal"))
                || (short_t == "z" && full_t.starts_with("zeitschrift"));
        }
        return true;
    }
    matches!(
        (short_t, full_t),
        ("natl", "national")
            | ("intl", "international")
            | ("int", "international")
            | ("annu", "annual")
            | ("am", "american")
            | ("eur", "european")
            | ("br", "british")
            | ("can", "canadian")
            | ("jpn", "japanese")
            | ("chin", "chinese")
            | ("soc", "society")
            | ("assoc", "association")
            | ("inst", "institute")
            | ("acad", "academy")
            | ("univ", "university")
            | ("dept", "department")
            | ("engr", "engineering")
            | ("eng", "engineering")
            | ("sci", "science")
            | ("sci", "sciences")
            | ("rev", "review")
            | ("rev", "reviews")
            | ("lett", "letter")
            | ("lett", "letters")
            | ("commun", "communication")
            | ("commun", "communications")
            | ("trans", "transactions")
            | ("proc", "proceedings")
            | ("conf", "conference")
            | ("symp", "symposium")
            | ("bull", "bulletin")
            | ("rep", "reports")
            | ("rep", "report")
            | ("res", "research")
            | ("appl", "applied")
            | ("theor", "theoretical")
            | ("exp", "experimental")
            | ("clin", "clinical")
            | ("med", "medicine")
            | ("med", "medical")
            | ("biol", "biology")
            | ("biol", "biological")
            | ("chem", "chemistry")
            | ("chem", "chemical")
            | ("phys", "physics")
            | ("phys", "physical")
            | ("math", "mathematics")
            | ("math", "mathematical")
            | ("stat", "statistics")
            | ("stat", "statistical")
            | ("comput", "computer")
            | ("comput", "computing")
            | ("comput", "computational")
            | ("syst", "systems")
            | ("intell", "intelligence")
            | ("mach", "machine")
            | ("anal", "analysis")
            | ("biobehav", "biobehavioral")
            | ("biobehav", "biobehavioural")
            | ("neurosci", "neuroscience")
            | ("neurosci", "neurosciences")
            | ("psychol", "psychology")
            | ("psychol", "psychological")
    )
}

/// Expands Chicago/Oxford elided end-pages (`1591-95` -> `1591-1595`, `725-38` -> `725-738`).
fn expand_elided_page_range(p: &str) -> String {
    let parts: Vec<&str> = p.split('-').collect();
    if parts.len() == 2 {
        let s = parts[0].trim();
        let e = parts[1].trim();
        if s.len() > e.len()
            && !e.is_empty()
            && s.chars().all(|c| c.is_ascii_digit())
            && e.chars().all(|c| c.is_ascii_digit())
        {
            let prefix = &s[..s.len() - e.len()];
            let candidate_end = format!("{}{}", prefix, e);
            if let (Ok(sn), Ok(en)) = (s.parse::<u64>(), candidate_end.parse::<u64>()) {
                if en >= sn {
                    return format!("{}-{}", s, candidate_end);
                }
            }
        }
    }
    p.to_string()
}

fn clean_vol_issue_token(raw: &str) -> String {
    let s = decode_html_entities(raw)
        .to_ascii_lowercase()
        .replace('–', "-")
        .replace('—', "-")
        .replace("--", "-");
    let stripped = s
        .trim()
        .trim_start_matches("volume")
        .trim_start_matches("vol.")
        .trim_start_matches("vol")
        .trim_start_matches("issue")
        .trim_start_matches("iss.")
        .trim_start_matches("no.")
        .trim_start_matches("number")
        .trim()
        .replace("supplement ", "s")
        .replace("suppl. ", "s")
        .replace("suppl ", "s");
    if stripped.chars().all(|c| c.is_ascii_digit()) {
        let trimmed_zeros = stripped.trim_start_matches('0');
        if trimmed_zeros.is_empty() {
            "0".to_string()
        } else {
            trimmed_zeros.to_string()
        }
    } else {
        stripped
    }
}

fn compare_volume_or_issue(
    fname: &str,
    raw_val: &str,
    norm_val: &str,
    ref_val: &str,
    cv: &CandidateVersion,
    pref_val: Option<String>,
) -> FieldComparison {
    let in_clean = clean_vol_issue_token(norm_val);
    let ref_clean = clean_vol_issue_token(ref_val);

    if in_clean == ref_clean {
        let exact = norm_val.trim().eq_ignore_ascii_case(ref_val.trim());
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_val.to_string()),
            preferred_value: pref_val,
            status: if exact {
                FieldStatus::Match
            } else {
                FieldStatus::Equivalent
            },
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: "卷期号与出版记录一致。".to_string(),
            suggestion: None,
        };
    }

    // Combined double/multi-issue truncation (e.g. Google Scholar exports `number = {1}` for combined issue `1-2` or `1/2`)
    if fname == "number" && !in_clean.is_empty() {
        let ref_parts: Vec<&str> = ref_clean
            .split(|c: char| matches!(c, '-' | '/' | '&' | ','))
            .map(|x| x.trim().trim_start_matches('0'))
            .filter(|x| !x.is_empty())
            .collect();
        if ref_parts.len() >= 2 && ref_parts[0] == in_clean {
            return FieldComparison {
                field: fname.to_string(),
                raw: Some(raw_val.to_string()),
                normalized: Some(norm_val.to_string()),
                reference_value: Some(ref_val.to_string()),
                preferred_value: pref_val,
                status: FieldStatus::Equivalent,
                severity: FieldSeverity::None,
                author_diffs: Vec::new(),
                evidence_ids: cv.evidence_ids.clone(),
                reason: format!(
                    "输入为合刊起始期号简写 `{}`（官方登记合刊期号为 `{}`），核验兼容。",
                    norm_val, ref_val
                ),
                suggestion: None,
            };
        }
    }

    FieldComparison {
        field: fname.to_string(),
        raw: Some(raw_val.to_string()),
        normalized: Some(norm_val.to_string()),
        reference_value: Some(ref_val.to_string()),
        preferred_value: pref_val,
        status: FieldStatus::Incorrect,
        severity: FieldSeverity::Error,
        author_diffs: Vec::new(),
        evidence_ids: cv.evidence_ids.clone(),
        reason: format!("字段 `{}` 值 `{}` 与证据记录 `{}` 不符。", fname, norm_val, ref_val),
        suggestion: Some(ref_val.to_string()),
    }
}

fn canonical_publisher_group(s: &str) -> Option<&'static str> {
    let l = fold_latin_diacritics(&decode_html_entities(s)).to_ascii_lowercase();
    if l.contains("elsevier")
        || l.contains("pergamon")
        || l.contains("north-holland")
        || l.contains("academic press")
        || l.contains("cell press")
    {
        Some("elsevier")
    } else if l.contains("springer")
        || l.contains("nature publishing")
        || l.contains("nature portfolio")
        || l.contains("macmillan")
        || l.contains("kluwer")
        || l.contains("birkhauser")
        || l.contains("palgrave")
        || l.contains("biomed central")
    {
        Some("springer_nature")
    } else if l.contains("wiley") || l.contains("blackwell") {
        Some("wiley")
    } else if l.contains("taylor & francis")
        || l.contains("taylor and francis")
        || l.contains("informa uk")
        || l.contains("routledge")
        || l.contains("crc press")
        || l.contains("chapman and hall")
        || l.contains("chapman & hall")
    {
        Some("taylor_francis")
    } else if l == "ieee"
        || l.contains("institute of electrical and electronics engineers")
        || l.starts_with("ieee ")
    {
        Some("ieee")
    } else if l == "acm"
        || l.contains("association for computing machinery")
        || l.starts_with("acm ")
    {
        Some("acm")
    } else if l == "aps" || l.contains("american physical society") {
        Some("aps")
    } else if l == "aip" || l.contains("american institute of physics") {
        Some("aip")
    } else if l == "iop" || l.contains("iop publishing") || l.contains("institute of physics") {
        Some("iop")
    } else if l == "acs" || l.contains("american chemical society") {
        Some("acs")
    } else if l == "rsc" || l.contains("royal society of chemistry") {
        Some("rsc")
    } else if l == "siam" || l.contains("society for industrial and applied mathematics") {
        Some("siam")
    } else if l == "ams" || l.contains("american mathematical society") {
        Some("ams")
    } else if l == "aaai"
        || l.contains("aaai press")
        || l.contains("advancement of artificial intelligence")
    {
        Some("aaai")
    } else if l == "acl" || l.contains("association for computational linguistics") {
        Some("acl")
    } else if l.contains("mit press") || l.contains("massachusetts institute of technology press") {
        Some("mit_press")
    } else if l == "oup" || l.contains("oxford university press") || l.contains("clarendon press") {
        Some("oup")
    } else if l == "cup" || l.contains("cambridge university press") {
        Some("cup")
    } else if l.contains("university of chicago press") {
        Some("chicago_press")
    } else if l.contains("princeton university press") {
        Some("princeton_press")
    } else if l.contains("harvard university press") {
        Some("harvard_press")
    } else if l.contains("stanford university press") {
        Some("stanford_press")
    } else if l.contains("harper") {
        Some("harper")
    } else if l.contains("addison-wesley")
        || l.contains("addison wesley")
        || l.contains("prentice hall")
        || l.contains("pearson")
    {
        Some("pearson_aw")
    } else if l.contains("mcgraw-hill") || l.contains("mcgraw hill") {
        Some("mcgraw_hill")
    } else if l.contains("mdpi") {
        Some("mdpi")
    } else if l == "plos" || l.contains("public library of science") {
        Some("plos")
    } else if l.contains("frontiers") {
        Some("frontiers")
    } else if l.contains("sage ") || l == "sage" {
        Some("sage")
    } else if l == "aaas" || l.contains("american association for the advancement of science") {
        Some("aaas")
    } else if l == "pnas" || l.contains("national academy of sciences") {
        Some("nas")
    } else {
        None
    }
}

fn expand_publisher_abbreviations(s: &str) -> String {
    fold_latin_diacritics(&decode_html_entities(s))
        .to_ascii_lowercase()
        .replace('&', " and ")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(|tok| match tok {
            "univ" | "u" => "university",
            "pr" => "press",
            "dept" => "department",
            "inst" => "institute",
            "soc" => "society",
            "assoc" | "assn" => "association",
            "acad" => "academy",
            "sci" => "science",
            "int" | "intl" => "international",
            "natl" => "national",
            "st" => "saint",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_publisher_legal_suffixes(s: &str) -> String {
    expand_publisher_abbreviations(s)
        .split_whitespace()
        .filter(|tok| {
            !matches!(
                *tok,
                "bv" | "ltd"
                    | "limited"
                    | "llc"
                    | "inc"
                    | "incorporated"
                    | "gmbh"
                    | "ag"
                    | "sa"
                    | "co"
                    | "corp"
                    | "corporation"
                    | "company"
                    | "publishing"
                    | "publications"
                    | "publishers"
                    | "publisher"
                    | "group"
                    | "the"
                    | "of"
                    | "and"
                    | "berlin"
                    | "heidelberg"
                    | "cham"
                    | "dordrecht"
                    | "uk"
                    | "london"
                    | "new"
                    | "york"
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn matches_parenthesized_acronym(short_s: &str, full_s: &str) -> bool {
    let clean_short = short_s
        .trim()
        .trim_matches(|c: char| c == '(' || c == ')')
        .to_ascii_lowercase();
    if clean_short.len() < 2 || clean_short.len() > 10 {
        return false;
    }
    let fl = full_s.to_ascii_lowercase();
    fl.contains(&format!("({})", clean_short))
}

fn single_publishers_equivalent(input_pub: &str, ref_pub: &str) -> bool {
    let exp_in = expand_publisher_abbreviations(input_pub);
    let exp_ref = expand_publisher_abbreviations(ref_pub);
    if exp_in == exp_ref {
        return true;
    }
    if let (Some(ga), Some(gb)) = (
        canonical_publisher_group(&exp_in),
        canonical_publisher_group(&exp_ref),
    ) {
        if ga == gb {
            return true;
        }
    }
    let stripped_a = strip_publisher_legal_suffixes(input_pub);
    let stripped_b = strip_publisher_legal_suffixes(ref_pub);
    (!stripped_a.is_empty() && stripped_a == stripped_b)
        || matches_parenthesized_acronym(input_pub, ref_pub)
        || matches_parenthesized_acronym(ref_pub, input_pub)
        || title_similarity(&exp_in, &exp_ref) >= 0.84
}

fn compare_publisher_field(
    fname: &str,
    raw_val: &str,
    norm_val: &str,
    ref_val: &str,
    norm: &NormalizedEntryData,
    cv: &CandidateVersion,
    pref_val: Option<String>,
) -> FieldComparison {
    let ref_clean = decode_html_entities(ref_val);
    if norm_val.trim().eq_ignore_ascii_case(ref_clean.trim()) {
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_clean),
            preferred_value: pref_val,
            status: FieldStatus::Match,
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: "出版方名称完全一致。".to_string(),
            suggestion: None,
        };
    }

    // Check against primary `ref_clean` AND every verified edition publisher in `cv.alt_publishers`!
    let mut candidate_pubs: Vec<String> = vec![ref_clean.clone()];
    for ap in &cv.alt_publishers {
        let clean_ap = decode_html_entities(ap);
        if !clean_ap.is_empty()
            && !candidate_pubs
                .iter()
                .any(|ep| ep.eq_ignore_ascii_case(&clean_ap))
        {
            candidate_pubs.push(clean_ap);
        }
    }

    if let Some(matched_pub) = candidate_pubs
        .iter()
        .find(|p| single_publishers_equivalent(norm_val, p))
    {
        let exact = norm_val.trim().eq_ignore_ascii_case(matched_pub.trim());
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(matched_pub.clone()),
            preferred_value: pref_val,
            status: if exact {
                FieldStatus::Match
            } else {
                FieldStatus::Equivalent
            },
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!(
                "出版方简称/版次出版社与已核实出版记录 `{}` 等价一致。",
                matched_pub
            ),
            suggestion: None,
        };
    }

    // Pre-ISBN / historical book rule: if user cited an older book (`year < 1980`) and catalog ONLY recorded
    // a modern POD facsimile reprint platform (e.g. `Creative Media Partners, LLC`, `CreateSpace`),
    // preserve the user's original historical publisher (`PD Hardy`, etc.) as `EQUIVALENT`!
    let is_book_work = matches!(
        norm.resource_category,
        ResourceCategory::Book | ResourceCategory::BookChapter
    ) || matches!(
        cv.version_type.as_str(),
        "BOOK_FORMAL" | "BOOK_CHAPTER_FORMAL"
    );
    let user_y = norm
        .normalized_fields
        .get("year")
        .and_then(|y| y.parse::<i32>().ok());
    let all_recorded_are_pod = !candidate_pubs.is_empty()
        && candidate_pubs
            .iter()
            .all(|p| is_pod_or_facsimile_reprint_publisher(p));

    if is_book_work
        && all_recorded_are_pod
        && user_y.map(|y| y < 1985).unwrap_or(false)
        && !is_pod_or_facsimile_reprint_publisher(norm_val)
    {
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(format!("{} (现代馆藏公版重印记录: {})", norm_val, ref_clean)),
            preferred_value: pref_val,
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::Info,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!(
                "馆藏记录 (`{}`) 为现代公版按需影印复刻商，已确认著作存在并保留所引历史原版出版机构 `{}`。",
                ref_clean, norm_val
            ),
            suggestion: None,
        };
    }

    FieldComparison {
        field: fname.to_string(),
        raw: Some(raw_val.to_string()),
        normalized: Some(norm_val.to_string()),
        reference_value: Some(ref_clean.clone()),
        preferred_value: pref_val,
        status: FieldStatus::Incorrect,
        severity: FieldSeverity::Error,
        author_diffs: Vec::new(),
        evidence_ids: cv.evidence_ids.clone(),
        reason: format!("字段 `publisher` 值 `{}` 与证据记录 `{}` 不符。", norm_val, ref_clean),
        suggestion: Some(ref_clean),
    }
}

fn urls_compatible(
    input_u: &str,
    ref_u: &str,
    norm: &NormalizedEntryData,
    cv: &CandidateVersion,
) -> bool {
    let iu = input_u.trim().trim_end_matches('/').to_ascii_lowercase();
    let ru = ref_u.trim().trim_end_matches('/').to_ascii_lowercase();
    if iu == ru || iu.trim_start_matches("https://").trim_start_matches("http://") == ru.trim_start_matches("https://").trim_start_matches("http://") {
        return true;
    }
    // Auxiliary arXiv URL on a confirmed paper
    if let Some(ax) = cv.arxiv_id.as_ref().or(norm.extracted_ids.arxiv_id.as_ref()) {
        if iu.contains("arxiv.org/") && iu.contains(&ax.to_ascii_lowercase()) {
            return true;
        }
    }
    // Contains same confirmed DOI or ACL ID
    if let Some(d) = &cv.doi {
        if iu.contains(&d.to_ascii_lowercase()) {
            return true;
        }
    }
    if let Some(acl) = &cv.acl_id {
        if iu.contains(&acl.to_ascii_lowercase()) {
            return true;
        }
    }
    // Valid scholarly publisher landing page (e.g. ScienceDirect PII link while Crossref gives doi.org)
    const SCHOLARLY_LANDING_HOSTS: &[&str] = &[
        "sciencedirect.com/",
        "linkinghub.elsevier.com/",
        "link.springer.com/",
        "ieeexplore.ieee.org/",
        "dl.acm.org/",
        "onlinelibrary.wiley.com/",
        "journals.aps.org/",
        "tandfonline.com/",
        "nature.com/",
        "science.org/",
        "pnas.org/",
        "academic.oup.com/",
        "cambridge.org/",
        "ncbi.nlm.nih.gov/",
        "pubmed.ncbi.nlm.nih.gov/",
        "europepmc.org/",
        "aclanthology.org/",
        "openreview.net/",
        "proceedings.mlr.press/",
        "papers.nips.cc/",
        "proceedings.neurips.cc/",
        "openaccess.thecvf.com/",
        "aaai.org/",
        "openlibrary.org/",
        "jstor.org/",
        "mdpi.com/",
        "frontiersin.org/",
        "journals.plos.org/",
        "iopscience.iop.org/",
        "pubs.acs.org/",
        "pubs.rsc.org/",
        "epubs.siam.org/",
    ];
    if (iu.starts_with("https://") || iu.starts_with("http://"))
        && SCHOLARLY_LANDING_HOSTS.iter().any(|h| iu.contains(h))
    {
        // Make sure input URL doesn't embed a DIFFERENT DOI!
        if let (Some(in_url_doi), Some(cv_doi)) = (normalize_doi_str(input_u), cv.doi.as_ref()) {
            return in_url_doi.eq_ignore_ascii_case(cv_doi);
        }
        return true;
    }
    false
}

fn is_explainable_venue_date_offset(
    input_y: Option<i32>,
    ref_y: Option<i32>,
    cv: &CandidateVersion,
    norm: &NormalizedEntryData,
) -> bool {
    let (Some(iy), Some(ry)) = (input_y, ref_y) else {
        return false;
    };
    if (iy - ry).abs() != 1 {
        return false;
    }
    let venue_combined = format!(
        "{} {} {}",
        cv.venue.as_deref().unwrap_or(""),
        norm.normalized_fields.get("booktitle").map(|s| s.as_str()).unwrap_or(""),
        norm.normalized_fields.get("journal").map(|s| s.as_str()).unwrap_or("")
    )
    .to_ascii_lowercase();

    let booktitle_embedded_year_matches = norm
        .normalized_fields
        .get("booktitle")
        .and_then(|bt| extract_four_digit_year(bt))
        .and_then(|ys| ys.parse::<i32>().ok())
        .map(|by| by == iy)
        .unwrap_or(false);

    venue_combined.contains("cscw")
        || venue_combined.contains("pacmhci")
        || venue_combined.contains("human-computer interaction")
        || venue_combined.contains("pvldb")
        || venue_combined.contains("vldb")
        || venue_combined.contains("pacmmod")
        || cv.date_type.as_deref() == Some("online")
        || booktitle_embedded_year_matches
}
