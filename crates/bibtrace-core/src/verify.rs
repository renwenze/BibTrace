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

        // Check if field is missing or blank in input
        if raw_opt.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            if optional_candidates_vec.iter().any(|o| o == fname) {
                if fname == "pages" && has_article_number_input(raw_fields, cited_version) {
                    continue; // Pages and article_number are substitutable (Sec 6.1, A07)!
                }
                if let Some(cv) = cited_version {
                    if let Some(confirmed_val) = get_candidate_field_for_entry(cv, fname, raw_fields) {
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

        let pref_val =
            preferred_version.and_then(|pv| get_candidate_field_for_entry(pv, fname, raw_fields));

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

        let cmp = compare_single_field(fname, &raw_val, &norm_val, raw_fields, norm, cv, pref_val);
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
    get_candidate_field_inner(cv, field, true)
}

fn get_candidate_field_for_entry(
    cv: &CandidateVersion,
    field: &str,
    raw_fields: &BTreeMap<String, String>,
) -> Option<String> {
    let has_separate_author = raw_fields
        .get("author")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    get_candidate_field_inner(cv, field, !has_separate_author)
}

fn get_candidate_field_inner(
    cv: &CandidateVersion,
    field: &str,
    allow_editor_fallback_to_authors: bool,
) -> Option<String> {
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
            if !cv.editors.is_empty() {
                Some(format_authors_list(&cv.editors))
            } else if allow_editor_fallback_to_authors && !cv.authors.is_empty() {
                Some(format_authors_list(&cv.authors))
            } else {
                None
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
    raw_fields: &BTreeMap<String, String>,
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
        get_candidate_field_for_entry(cv, fname, raw_fields)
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
            let allow_single_author_catalog_stub = matches!(
                norm.resource_category,
                ResourceCategory::Book | ResourceCategory::BookChapter
            ) || matches!(
                cv.version_type.as_str(),
                "BOOK_FORMAL" | "BOOK_CHAPTER_FORMAL"
            ) || cv.year.map(|y| y < 2000).unwrap_or(false);
            let mut cmp = compare_authors_detailed(
                raw_val,
                norm_val,
                in_list,
                ref_list,
                &ref_val,
                pref_val,
                &cv.evidence_ids,
                allow_single_author_catalog_stub,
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
                    let explicitly_claims_first_ed = norm
                        .normalized_fields
                        .get("edition")
                        .and_then(|ed| normalize_edition_number(ed))
                        .map(|n| n == 1)
                        .unwrap_or(false);
                    let in_multi_edition_span = match (min_y, max_y) {
                        (Some(mn), Some(mx)) if mx > mn => iy >= mn - 1 && iy <= mx + 1,
                        _ => false,
                    };
                    // Direction A: Database holds first/earlier edition (e.g. 1983), user cites a later reprint / revised edition / digitized e-book (e.g. 2012)
                    let is_later_reprint_or_edition = match min_y {
                        Some(mn) => {
                            iy >= mn && iy <= 2028 && !(explicitly_claims_first_ed && iy > mn + 2)
                        }
                        None => false,
                    };
                    // Direction B: User cites earlier print edition (e.g. 1687 / 1967 / 1989 / 2005), database indexed a later edition or digitized reprint (e.g. 1985 / 1996 / 2007 / 2017)
                    let is_earlier_print_vs_modern_reprint = match (min_y, max_y) {
                        (Some(mn), Some(mx)) => {
                            (1450..=mx).contains(&iy)
                                && ((mn - iy) <= 60
                                    || is_pod_record
                                    || cv.date_type.as_deref() == Some("online")
                                    || mx >= 1995)
                        }
                        _ => false,
                    };
                    in_multi_edition_span
                        || is_later_reprint_or_edition
                        || is_earlier_print_vs_modern_reprint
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
                    reference_value: Some(format!("{} (其他已知版次/首版年份: {})", norm_val, ref_val)),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::Info,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!(
                        "著作已核实存在：所引版次/重印/电子化年份 ({}) 与书目库登记的首版或其他版次年份 ({}) 属于同一著作的多版次跨度，核验等价兼容。",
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
            norm,
            cv,
            pref_val,
        ),
        "pages" => {
            let in_p = normalize_pages(raw_val);
            let ref_p = normalize_pages(&ref_val);
            let expanded_in = expand_elided_page_range(&in_p);
            let expanded_ref = expand_elided_page_range(&ref_p);
            let stripped_colon_in = strip_colon_article_prefix(&expanded_in);
            let stripped_colon_ref = strip_colon_article_prefix(&expanded_ref);
            let collapsed_single_in = collapse_identical_page_bounds(&stripped_colon_in);
            let collapsed_single_ref = collapse_identical_page_bounds(&stripped_colon_ref);

            let matches_art_no = cv
                .article_number
                .as_ref()
                .map(|an| {
                    let clean_an = normalize_pages(an);
                    in_p.eq_ignore_ascii_case(&clean_an)
                        || stripped_colon_in.eq_ignore_ascii_case(&clean_an)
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
            let is_ref_first_page_only = !ref_p.is_empty()
                && !ref_p.contains('-')
                && is_numeric_page_span(&expanded_in)
                && expanded_in
                    .split('-')
                    .next()
                    .map(|start| start.eq_ignore_ascii_case(&ref_p))
                    .unwrap_or(false);

            // Electronic article number embedded in official DOI suffix (e.g. `pages = {e1002442}` vs DOI `10.1371/journal.pcbi.1002442`
            // or `pages = {104555}` vs DOI `10.1016/j.neubiorev.2022.104555` when PubMed/OpenAlex stored `1-14`)!
            let matches_doi_article_id = if !stripped_colon_in.contains('-') {
                let clean_art = stripped_colon_in.trim_start_matches(['e', 'E']);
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

            // Electronic article identifier vs physical/PDF page range coexistence
            // (e.g. `pages = {17--24}` while Crossref/OJS stored article ID `A28` for `10.17815/cd.2020.28` / `.../view/A28/40`,
            //  or `pages = {e1002442}` vs `1-14`)!
            let is_article_id_vs_page_range =
                is_article_code_vs_pdf_pagination(&in_p, &expanded_in, &ref_p, &expanded_ref, cv, norm);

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
                || stripped_colon_in.eq_ignore_ascii_case(&stripped_colon_ref)
                || collapsed_single_in.eq_ignore_ascii_case(&collapsed_single_ref)
                || matches_art_no
                || matches_doi_article_id
                || is_article_id_vs_page_range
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
                    reason: "页码简写、文章号前缀或 PDF 起止页码与电子文章编号并存，核验等价兼容。".to_string(),
                    suggestion: None,
                }
            } else if is_first_page_only || is_ref_first_page_only {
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
                    reason: if is_ref_first_page_only {
                        format!(
                            "数据库仅登记了起始页码 `{}`，输入提供了完整起止页码 `{}`，核验兼容。",
                            ref_p, norm_val
                        )
                    } else {
                        format!(
                            "仅标注起始页码（符合 APS/物理等单起始页学术引用惯例；完整页码范围为 `{}`）。",
                            ref_p
                        )
                    },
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
            let ref_candidates: Vec<&str> = ref_val
                .split(|c: char| matches!(c, ',' | ';' | '|'))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let matched_isbn = ref_candidates
                .iter()
                .copied()
                .find(|cand_ib| isbns_equivalent(raw_val, cand_ib));
            let is_multi_edition_work = matches!(
                norm.resource_category,
                ResourceCategory::Book
                    | ResourceCategory::BookChapter
                    | ResourceCategory::ConferencePaper
            );
            if let Some(hit_ib) = matched_isbn {
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(hit_ib.to_string()),
                    preferred_value: pref_val,
                    status: FieldStatus::Match,
                    severity: FieldSeverity::None,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: "ISBN（含精装/平装/电子版及 10/13 位换算）一致。".to_string(),
                    suggestion: None,
                }
            } else if is_multi_edition_work
                && is_syntactically_valid_isbn(raw_val)
                && ref_candidates.iter().any(|c| is_syntactically_valid_isbn(c))
            {
                let first_ref = ref_candidates.first().copied().unwrap_or(&ref_val);
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(format!("{} (其他装帧/印次登记: {})", norm_val, first_ref)),
                    preferred_value: pref_val,
                    status: FieldStatus::Equivalent,
                    severity: FieldSeverity::Info,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!(
                        "著作/会议录已核实一致：输入 ISBN `{}` 与书目库另一装帧或印次（精装/平装/电子版）ISBN `{}` 并存兼容。",
                        norm_val, first_ref
                    ),
                    suggestion: None,
                }
            } else {
                let first_ref = ref_candidates.first().copied().unwrap_or(&ref_val).to_string();
                FieldComparison {
                    field: fname.to_string(),
                    raw: Some(raw_val.to_string()),
                    normalized: Some(norm_val.to_string()),
                    reference_value: Some(first_ref.clone()),
                    preferred_value: pref_val,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: cv.evidence_ids.clone(),
                    reason: format!("ISBN `{}` 与登记记录 `{}` 不符。", norm_val, first_ref),
                    suggestion: Some(first_ref),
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

fn is_bogus_metadata_author_entry(a: &AuthorName) -> bool {
    let raw_l = a.raw.to_ascii_lowercase();
    let fam_l = a.family.to_ascii_lowercase();
    raw_l.contains('@')
        || raw_l.contains("electronic mail")
        || raw_l.contains("e-mail")
        || fam_l.starts_with("department of ")
        || raw_l.starts_with(",department")
        || raw_l.starts_with("department of ")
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
    allow_single_author_catalog_stub: bool,
) -> FieldComparison {
    let has_et_al = in_authors.iter().any(|a| a.is_others)
        || raw_val.to_ascii_lowercase().contains("et al");
    let real_in: Vec<&AuthorName> = in_authors.iter().filter(|a| !a.is_others).collect();
    let filtered_ref: Vec<&AuthorName> = ref_authors
        .iter()
        .filter(|a| !a.is_others && !is_bogus_metadata_author_entry(a))
        .collect();
    if filtered_ref.is_empty() && ref_authors.iter().any(|a| is_bogus_metadata_author_entry(a)) {
        return FieldComparison {
            field: "author".to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: None,
            preferred_value: pref_val,
            status: FieldStatus::Unknown,
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: ev_ids.to_vec(),
            reason: "上游元数据作者字段混入邮箱/机构地址异常文本，跳过误判并保留原文献作者。".to_string(),
            suggestion: None,
        };
    }
    let real_ref: Vec<&AuthorName> = if filtered_ref.is_empty() {
        ref_authors.iter().filter(|a| !a.is_others).collect()
    } else {
        filtered_ref
    };

    // Book & pre-2000 catalog stub protection: Open Library and early Crossref records frequently
    // indexed ONLY the 1st author (`Eigen, Manfred`; `Hairer, Ernst`; `Cannon, W. B.`) while the `.bib`
    // properly lists all co-authors (`Eigen, Manfred and Schuster, Peter`).
    if allow_single_author_catalog_stub
        && real_ref.len() == 1
        && real_in.len() >= 2
        && authors_compatible(real_in[0], real_ref[0])
    {
        return FieldComparison {
            field: "author".to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(format!("{} (馆藏简录首作者: {})", norm_val, ref_display)),
            preferred_value: pref_val,
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::Info,
            author_diffs: Vec::new(),
            evidence_ids: ev_ids.to_vec(),
            reason: format!(
                "第一作者 `{}` 核实一致（书目库/早期索引仅简录了首作者 `{}`，保留完整合著者序列）。",
                real_in[0].raw, ref_display
            ),
            suggestion: None,
        };
    }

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
    norm: &NormalizedEntryData,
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

    // `@book` with redundant `booktitle` repeating the book's own `title` while Crossref put series name in `venue`
    if fname == "booktitle"
        && norm.resource_category == ResourceCategory::Book
        && title_similarity(norm_val, &cv.title) >= 0.88
    {
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(format!("{} (所属丛书: {})", cv.title, ref_val)),
            preferred_value: Some(norm_val.to_string()),
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::None,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: "专著书名与条目核实一致（数据库容器字段登记为所属丛书名，核验兼容）。".to_string(),
            suggestion: None,
        };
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
    } else if is_generic_series_or_repository_container(ref_val)
        && !is_generic_series_or_repository_container(norm_val)
    {
        // Never overwrite a real journal/conference name (e.g. `Sitzungberichte der Königlich Preussischen Akademie der Wissenschaften`
        // or `European Conference on Computer Vision`) with an OA institutional repository (`Publication Server (...)`, `ePrints Soton`,
        // `VU Research Portal`) or publisher monograph series (`Lecture Notes in Computer Science`, `Springer eBooks`)!
        FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(format!("{} (数据源登记丛书/馆藏镜像: {})", norm_val, ref_val)),
            preferred_value: Some(norm_val.to_string()),
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::Info,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!(
                "数据源登记容器 `{}` 为出版丛书总称或机构知识库镜像，保留原条目所引具体会议/期刊名称 `{}`。",
                ref_val, norm_val
            ),
            suggestion: None,
        }
    } else {
        let clean_ref = crate::normalize::sanitize_canonical_venue_name(ref_val);
        let clean_pref = pref_val.map(|pv| crate::normalize::sanitize_canonical_venue_name(&pv));
        FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(clean_ref.clone()),
            preferred_value: clean_pref,
            status: FieldStatus::Incorrect,
            severity: FieldSeverity::Error,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!("出版物名称 `{}` 与核实容器 `{}` 不匹配。", norm_val, clean_ref),
            suggestion: Some(clean_ref),
        }
    }
}

fn is_generic_series_or_repository_container(v: &str) -> bool {
    let l = fold_latin_diacritics(&decode_html_entities(v)).to_ascii_lowercase();
    let tl = l.trim();
    // 1. Institutional Open-Access Repositories & Preprint/Working-Paper Portals
    if tl.starts_with("publication server")
        || tl.starts_with("elib (")
        || tl.starts_with("elib ")
        || tl.starts_with("eprints ")
        || tl.contains("research portal")
        || tl.contains("institutional repository")
        || tl.contains("digital repository")
        || tl.contains("digital commons")
        || tl.starts_with("repec:")
        || tl.contains("research papers in economics")
        || tl.starts_with("hal (")
        || tl.starts_with("hal-")
        || tl.starts_with("slub ")
        || tl.starts_with("qucosa")
        || tl.starts_with("econstor")
        || tl.starts_with("ssoar")
        || tl.starts_with("philpapers")
    {
        return true;
    }
    // 2. Publisher eBook Umbrellas & Conference/Monograph Book Series (`LNCS`, `LNCE`, `LNB`, `CCIS`, `AISC`, `SSDC`, etc.)
    if tl.ends_with(" ebooks")
        || tl.ends_with(" ebook")
        || tl.starts_with("lecture notes in ")
        || tl.starts_with("springer series in ")
        || tl.starts_with("springer tracts in ")
        || tl.starts_with("studies in systems, decision and control")
        || tl.starts_with("studies in computational intelligence")
        || tl.starts_with("studies in fuzziness")
        || tl.starts_with("communications in computer and information science")
        || tl.starts_with("advances in intelligent systems and computing")
        || tl.starts_with("ifip advances in information and communication technology")
        || tl.starts_with("emergence, complexity and computation")
        || tl.starts_with("progress in marine science and technology")
    {
        return true;
    }
    false
}

fn strip_venue_subtitle_or_prefix_acronym(v: &str) -> String {
    // Normalize NLM/MEDLINE `. Series,` notation like `Physical review. E, Statistical physics...` -> `Physical review E: Statistical physics...`
    static NLM_SERIES_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)^([A-Za-z][A-Za-z\s]+?)\.\s+([A-Z])\s*,\s*(.+)$").unwrap()
    });
    let mut s = if let Some(cap) = NLM_SERIES_RE.captures(v.trim()) {
        format!("{} {}: {}", &cap[1], &cap[2], &cap[3])
    } else {
        v.trim().to_string()
    };

    // Strip descriptive journal subtitle after `:`, `—`, `–`, or `-Statistical`
    for sep in &[":", "—", "–", "-Statistical", "-statistical"] {
        if let Some(idx) = s.find(sep) {
            let head = s[..idx].trim();
            if head.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 5 {
                s = head.to_string();
                break;
            }
        }
    }

    // Strip leading redundant acronym prefix like `SNE Simulation Notes Europe` -> `Simulation Notes Europe`
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.len() >= 3 {
        let first = words[0];
        if (2..=6).contains(&first.len()) && first.chars().all(|c| c.is_ascii_uppercase()) {
            let rest_initials: String = words[1..]
                .iter()
                .filter(|w| {
                    !matches!(
                        w.to_ascii_lowercase().as_str(),
                        "of" | "the" | "in" | "on" | "and" | "for"
                    )
                })
                .filter_map(|w| w.chars().next())
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if rest_initials.starts_with(first) {
                return words[1..].join(" ");
            }
        }
    }
    s
}

fn venues_equivalent(a: &str, b: &str) -> bool {
    let a_dec = crate::normalize::sanitize_canonical_venue_name(a);
    let b_dec = crate::normalize::sanitize_canonical_venue_name(b);
    if canonical_title_for_match(&a_dec) == canonical_title_for_match(&b_dec) {
        return true;
    }
    if title_similarity(&a_dec, &b_dec) >= 0.72 {
        return true;
    }
    if iso4_journal_abbrev_equivalent(&a_dec, &b_dec) {
        return true;
    }

    // Compare after stripping optional journal subtitle (`Physical Review E—Statistical...` <-> `Physical Review E`,
    // `Millennium` <-> `Millennium: Journal of International Studies`, `SNE Simulation Notes Europe` <-> `Simul. Notes Eur.`)
    let a_head = strip_venue_subtitle_or_prefix_acronym(&a_dec);
    let b_head = strip_venue_subtitle_or_prefix_acronym(&b_dec);
    if !a_head.is_empty() && !b_head.is_empty() {
        if canonical_title_for_match(&a_head) == canonical_title_for_match(&b_head)
            || iso4_journal_abbrev_equivalent(&a_head, &b_head)
        {
            return true;
        }
    }

    // Short conference acronym matching leading conference token (e.g. `ECMS` <-> `ECMS 2021 Proceedings...`)
    let a_trim = a_dec.trim();
    let b_trim = b_dec.trim();
    if (3..=10).contains(&a_trim.len())
        && a_trim.chars().all(|c| c.is_ascii_alphanumeric())
        && b_trim
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .map(|first| first.eq_ignore_ascii_case(a_trim))
            .unwrap_or(false)
    {
        return true;
    }
    if (3..=10).contains(&b_trim.len())
        && b_trim.chars().all(|c| c.is_ascii_alphanumeric())
        && a_trim
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .map(|first| first.eq_ignore_ascii_case(b_trim))
            .unwrap_or(false)
    {
        return true;
    }

    let al = fold_latin_diacritics(&a_dec).to_ascii_lowercase();
    let bl = fold_latin_diacritics(&b_dec).to_ascii_lowercase();

    // Royal Society Series B (`Proceedings. Biological sciences` / `Proc. R. Soc. B` <-> `Proceedings of the Royal Society B: Biological Sciences`)
    if (al.contains("biological sciences") && al.contains("proceedings"))
        && (bl.contains("biological sciences") && bl.contains("royal society"))
        || (bl.contains("biological sciences") && bl.contains("proceedings"))
            && (al.contains("biological sciences") && al.contains("royal society"))
    {
        return true;
    }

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
            &["pnas", "proc natl acad sci", "proceedings of the national academy of sciences"],
            &["pnas", "proc natl acad sci", "proceedings of the national academy of sciences"],
        ),
        (
            &["prl", "phys rev lett", "physical review letters"],
            &["prl", "phys rev lett", "physical review letters"],
        ),
        (
            &["jacs", "j am chem soc", "journal of the american chemical society"],
            &["jacs", "j am chem soc", "journal of the american chemical society"],
        ),
        (
            &["angew chem int ed", "angewandte chemie international edition", "angewandte chemie"],
            &["angew chem int ed", "angewandte chemie international edition", "angewandte chemie"],
        ),
        (
            &["jama", "journal of the american medical association"],
            &["jama", "journal of the american medical association"],
        ),
        (
            &["bmj", "british medical journal"],
            &["bmj", "british medical journal"],
        ),
        (
            &["jmlr", "j mach learn res", "journal of machine learning research"],
            &["jmlr", "j mach learn res", "journal of machine learning research"],
        ),
        (
            &["tpami", "ieee tpami", "pattern analysis and machine intelligence"],
            &["tpami", "ieee tpami", "pattern analysis and machine intelligence"],
        ),
        (
            &["tkde", "ieee tkde", "knowledge and data engineering"],
            &["tkde", "ieee tkde", "knowledge and data engineering"],
        ),
        (
            &["tog", "acm trans graph", "transactions on graphics"],
            &["tog", "acm trans graph", "transactions on graphics"],
        ),
        (
            &["nar", "nucleic acids res", "nucleic acids research"],
            &["nar", "nucleic acids res", "nucleic acids research"],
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
        let hit_a = grp1.iter().any(|k| contains_venue_token_phrase(&al, k));
        let hit_b = grp2.iter().any(|k| contains_venue_token_phrase(&bl, k));
        if hit_a && hit_b {
            return true;
        }
    }
    false
}

fn contains_venue_token_phrase(haystack: &str, needle: &str) -> bool {
    let h_words: Vec<&str> = haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let n_words: Vec<&str> = needle
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if n_words.is_empty() || h_words.len() < n_words.len() {
        return false;
    }
    h_words.windows(n_words.len()).any(|w| w == n_words.as_slice())
}

/// Ordered-prefix ISO-4 journal abbreviation matcher across all scientific disciplines:
/// e.g. `Phys. Rev. E` <-> `Physical Review E`, `Neurosci. Biobehav. Rev.` <-> `Neuroscience & Biobehavioral Reviews`,
/// `Proc. Natl. Acad. Sci.` / `Proc. Natl. Acad. Sci. U.S.A.` <-> `Proceedings of the National Academy of Sciences`.
fn iso4_journal_abbrev_equivalent(a: &str, b: &str) -> bool {
    let clean_a = crate::normalize::sanitize_canonical_venue_name(a);
    let clean_b = crate::normalize::sanitize_canonical_venue_name(b);
    let toks_a = extract_iso4_venue_tokens(&clean_a);
    let toks_b = extract_iso4_venue_tokens(&clean_b);
    if toks_a.len() < 2 || toks_a.len() != toks_b.len() {
        return false;
    }
    toks_a
        .iter()
        .zip(toks_b.iter())
        .all(|(ta, tb)| iso4_token_matches(ta, tb) || iso4_token_matches(tb, ta))
}

fn extract_iso4_venue_tokens(s: &str) -> Vec<String> {
    static TRAILING_USA_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)\b(?:of\s+the\s+united\s+states\s+of\s+america|united\s+states\s+of\s+america|u\.?\s*s\.?\s*a\.?)\s*$")
            .unwrap()
    });
    let folded = fold_latin_diacritics(s).to_ascii_lowercase();
    let without_usa = TRAILING_USA_RE.replace(&folded, " ");
    without_usa
        .replace('&', " ")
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

fn strip_colon_article_prefix(p: &str) -> String {
    let parts: Vec<&str> = p.split('-').collect();
    if parts.len() == 2 {
        let a = parts[0].rsplit_once(':').map(|(_, r)| r.trim()).unwrap_or(parts[0].trim());
        let b = parts[1].rsplit_once(':').map(|(_, r)| r.trim()).unwrap_or(parts[1].trim());
        format!("{}-{}", a, b)
    } else if let Some((_, rhs)) = p.rsplit_once(':') {
        rhs.trim().to_string()
    } else {
        p.to_string()
    }
}

fn collapse_identical_page_bounds(p: &str) -> String {
    if let Some((a, b)) = p.split_once('-') {
        if !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()) {
            return a.trim().to_string();
        }
    }
    p.to_string()
}

fn is_syntactically_valid_isbn(raw: &str) -> bool {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
        .collect();
    clean.len() == 10 || clean.len() == 13
}

fn parse_roman_numeral(s: &str) -> Option<u32> {
    let up = s.trim().to_ascii_uppercase();
    if up.is_empty()
        || !up
            .chars()
            .all(|c| matches!(c, 'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M'))
    {
        return None;
    }
    let mut total = 0i32;
    let mut prev = 0i32;
    for ch in up.chars().rev() {
        let val = match ch {
            'I' => 1,
            'V' => 5,
            'X' => 10,
            'L' => 50,
            'C' => 100,
            'D' => 500,
            'M' => 1000,
            _ => return None,
        };
        if val < prev {
            total -= val;
        } else {
            total += val;
            prev = val;
        }
    }
    if (1..=3999).contains(&total) {
        Some(total as u32)
    } else {
        None
    }
}

fn clean_vol_issue_token(raw: &str) -> String {
    let s = decode_html_entities(raw)
        .to_ascii_lowercase()
        .replace('–', "-")
        .replace('—', "-")
        .replace("--", "-")
        .replace('/', "-");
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
    } else if let Some(rn) = parse_roman_numeral(&stripped) {
        rn.to_string()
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
            reason: "卷期号（含罗马数字/斜杠格式规范化）与出版记录一致。".to_string(),
            suggestion: None,
        };
    }

    // Combined double/multi-volume or multi-issue truncation (e.g. `volume = {436}` for `436-437`, `number = {1}` for `1-2`)
    if !in_clean.is_empty() && !in_clean.contains('-') {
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
                    "输入为合卷/合刊起始号简写 `{}`（官方登记为 `{}`），核验兼容。",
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

    // OA repository / library archive stored as `publisher` in OpenAlex/DataCite (`arXiv`, `SLUB Dresden`, `Zenodo`)
    let ref_l = ref_clean.to_ascii_lowercase();
    if is_generic_series_or_repository_container(&ref_clean)
        || matches!(ref_l.as_str(), "arxiv" | "zenodo" | "hal" | "ssrn")
    {
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(format!("{} (馆藏/预印本库镜像: {})", norm_val, ref_clean)),
            preferred_value: Some(norm_val.to_string()),
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::Info,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!(
                "数据源登记出版方 `{}` 为数字馆藏或预印本托管库，保留原条目实际出版机构 `{}`。",
                ref_clean, norm_val
            ),
            suggestion: None,
        };
    }

    // On confirmed `@article` (`JournalPaper`), Google Scholar exports sometimes put digital archive platform
    // (`JSTOR`, `Wiley Online Library`, `ScienceDirect`) or the journal's own name into `publisher`
    let in_l = norm_val.trim().to_ascii_lowercase();
    let is_digital_archive_host = matches!(
        in_l.as_str(),
        "jstor"
            | "wiley online library"
            | "sciencedirect"
            | "springerlink"
            | "project muse"
            | "pubmed central"
            | "ieee xplore"
            | "acm digital library"
    );
    let matches_journal_self = cv
        .venue
        .as_deref()
        .map(|vn| venues_equivalent(norm_val, vn))
        .unwrap_or(false);
    if norm.resource_category == ResourceCategory::JournalPaper
        && (is_digital_archive_host || matches_journal_self)
    {
        return FieldComparison {
            field: fname.to_string(),
            raw: Some(raw_val.to_string()),
            normalized: Some(norm_val.to_string()),
            reference_value: Some(ref_clean.clone()),
            preferred_value: pref_val,
            status: FieldStatus::Equivalent,
            severity: FieldSeverity::Info,
            author_diffs: Vec::new(),
            evidence_ids: cv.evidence_ids.clone(),
            reason: format!(
                "期刊论文已核实一致：输入 `publisher` 为全文检索托管平台或期刊名本身（官方登记出版商为 `{}`），核验兼容。",
                ref_clean
            ),
            suggestion: None,
        };
    }

    // Official DOI registrant / journal family match overrides noisy upstream publisher mis-mappings
    // (e.g. OpenAlex labeling PLOS `10.1371/journal.pcsy...` as `Springer Science+Business Media` while user has `Public Library of Science`)
    if let Some(in_grp) = canonical_publisher_group(norm_val) {
        let doi_grp = cv.doi.as_deref().and_then(|d| {
            let dl = d.to_ascii_lowercase();
            if dl.starts_with("10.1371/") {
                Some("plos")
            } else if dl.starts_with("10.1103/") {
                Some("aps")
            } else if dl.starts_with("10.1063/") {
                Some("aip")
            } else if dl.starts_with("10.1088/") {
                Some("iop")
            } else if dl.starts_with("10.1145/") {
                Some("acm")
            } else if dl.starts_with("10.1109/") {
                Some("ieee")
            } else {
                None
            }
        });
        let venue_grp = cv.venue.as_deref().and_then(canonical_publisher_group);
        if doi_grp == Some(in_grp) || venue_grp == Some(in_grp) {
            return FieldComparison {
                field: fname.to_string(),
                raw: Some(raw_val.to_string()),
                normalized: Some(norm_val.to_string()),
                reference_value: Some(norm_val.to_string()),
                preferred_value: Some(norm_val.to_string()),
                status: FieldStatus::Equivalent,
                severity: FieldSeverity::None,
                author_diffs: Vec::new(),
                evidence_ids: cv.evidence_ids.clone(),
                reason: "输入出版商与该文献官方 DOI 注册机构/期刊出版集团一致，核验通过。".to_string(),
                suggestion: None,
            };
        }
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

fn is_numeric_page_span(s: &str) -> bool {
    let Some((a, b)) = s.split_once('-') else {
        return false;
    };
    let (Ok(start), Ok(end)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) else {
        return false;
    };
    start >= 1 && end >= start && (end - start) <= 400
}

fn looks_like_electronic_article_code(
    tok: &str,
    cv: &CandidateVersion,
    norm: &NormalizedEntryData,
) -> bool {
    let t = tok.trim();
    if t.is_empty() || t.contains('-') || t.contains(' ') {
        return false;
    }
    let has_alpha = t.chars().any(|c| c.is_ascii_alphabetic());
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    // Alphanumeric article code like `A28`, `e1002442`, `L104`, `eaaz1234`
    if has_alpha && has_digit && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
        return true;
    }
    // Zero-padded or >=5-digit electronic article ID like `045001`, `104555`
    if t.chars().all(|c| c.is_ascii_digit()) && (t.starts_with('0') || t.len() >= 5) {
        return true;
    }
    // Embedded directly in entry's URL path (`/view/A28/`) or DOI suffix
    let tl = t.to_ascii_lowercase();
    if let Some(u) = norm.normalized_fields.get("url") {
        let ul = u.to_ascii_lowercase();
        if ul.contains(&format!("/{}/", tl)) || ul.ends_with(&format!("/{}", tl)) {
            return true;
        }
    }
    if let Some(d) = &cv.doi {
        let dl = d.to_ascii_lowercase();
        let digits_only: String = tl.chars().filter(|c| c.is_ascii_digit()).collect();
        if !digits_only.is_empty()
            && has_alpha
            && (dl.ends_with(&format!(".{}", digits_only))
                || dl.ends_with(&format!("/{}", digits_only)))
        {
            return true;
        }
    }
    false
}

fn is_article_code_vs_pdf_pagination(
    in_p: &str,
    expanded_in: &str,
    ref_p: &str,
    expanded_ref: &str,
    cv: &CandidateVersion,
    norm: &NormalizedEntryData,
) -> bool {
    (is_numeric_page_span(expanded_in) && looks_like_electronic_article_code(ref_p, cv, norm))
        || (is_numeric_page_span(expanded_ref) && looks_like_electronic_article_code(in_p, cv, norm))
}

fn urls_compatible(
    input_u: &str,
    ref_u: &str,
    norm: &NormalizedEntryData,
    cv: &CandidateVersion,
) -> bool {
    let iu = input_u.trim().trim_end_matches('/').to_ascii_lowercase();
    let ru = ref_u.trim().trim_end_matches('/').to_ascii_lowercase();
    if iu == ru
        || iu
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            == ru
                .trim_start_matches("https://")
                .trim_start_matches("http://")
    {
        return true;
    }

    if !(iu.starts_with("https://") || iu.starts_with("http://")) {
        return false;
    }

    // If the URL embeds a DOI, verify it matches `cv.doi` (if `cv.doi` is present)
    if let (Some(in_url_doi), Some(cv_doi)) = (normalize_doi_str(input_u), cv.doi.as_ref()) {
        return in_url_doi.eq_ignore_ascii_case(cv_doi);
    }

    // If the URL is an arXiv link, verify its arXiv ID matches (when known)
    if iu.contains("arxiv.org/") {
        if let (Some(in_ax), Some(ref_ax)) = (
            extract_base_arxiv_id(input_u),
            cv.arxiv_id.as_ref().or(norm.extracted_ids.arxiv_id.as_ref()),
        ) {
            let ref_base = extract_base_arxiv_id(ref_ax).unwrap_or_else(|| ref_ax.clone());
            return in_ax.eq_ignore_ascii_case(&ref_base);
        }
    }

    // If the URL is an ACL Anthology link, verify its ACL ID matches (when known)
    if iu.contains("aclanthology.org/") {
        if let Some(acl) = &cv.acl_id {
            return iu.contains(&acl.to_ascii_lowercase());
        }
    }

    // Otherwise, any valid HTTPS/HTTP publisher / OJS journal / repository / PDF landing URL
    // (such as `https://collective-dynamics.eu/index.php/cod/article/view/A28/40`) on a confirmed
    // paper is a legitimate landing link and must NOT be falsely flagged against `https://doi.org/...`!
    url::Url::parse(input_u.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.contains('.')))
        .unwrap_or(false)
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
    // 1. Retroactive arXiv self-archiving of an earlier formal paper (e.g. Helbing 1992 Complex Systems uploaded as `cond-mat/9805213` in 1998)
    if cv.arxiv_id.is_some() && cv.doi.is_none() && iy < ry && iy >= 1950 {
        return true;
    }
    // 2. Conference year explicitly embedded in `booktitle` (e.g. `(ECP-01)` / `2001`) while OpenAlex only indexed a later retro-digitization upload year
    let booktitle_embedded_year_matches = norm
        .normalized_fields
        .get("booktitle")
        .map(|bt| {
            let y2 = format!("-{:02})", iy.rem_euclid(100));
            let y2_sp = format!("'{:02}", iy.rem_euclid(100));
            extract_four_digit_year(bt)
                .and_then(|ys| ys.parse::<i32>().ok())
                .map(|by| by == iy)
                .unwrap_or(false)
                || bt.contains(&y2)
                || bt.contains(&y2_sp)
        })
        .unwrap_or(false);
    if booktitle_embedded_year_matches && cv.venue.is_none() && iy < ry {
        return true;
    }
    // 3. Conference held year vs post-proceedings LNCS/LNCE book publication lag (1–2 years, e.g. TGF 2022 published in LNCE 2024)
    if norm.resource_category == ResourceCategory::ConferencePaper && (1..=2).contains(&(ry - iy)) {
        return true;
    }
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

    venue_combined.contains("cscw")
        || venue_combined.contains("pacmhci")
        || venue_combined.contains("human-computer interaction")
        || venue_combined.contains("pvldb")
        || venue_combined.contains("vldb")
        || venue_combined.contains("pacmmod")
        || cv.date_type.as_deref() == Some("online")
        || booktitle_embedded_year_matches
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AuthorName, SourceRole};

    #[test]
    fn book_later_edition_2012_vs_first_edition_1983_passes_while_journal_article_fails() {
        let mut raw_fields = BTreeMap::new();
        raw_fields.insert("title".to_string(), "Theory of Optimal Experiments".to_string());
        raw_fields.insert("author".to_string(), "Fedorov, V. V.".to_string());
        raw_fields.insert("year".to_string(), "2012".to_string());
        raw_fields.insert("publisher".to_string(), "Elsevier".to_string());

        let norm_book = NormalizedEntryData {
            normalized_fields: raw_fields.clone(),
            authors: vec![AuthorName {
                raw: "Fedorov, V. V.".to_string(),
                family: "Fedorov".to_string(),
                given: "V. V.".to_string(),
                normalized_full: "v v fedorov".to_string(),
                initials: "vv".to_string(),
                is_institution: false,
                is_others: false,
            }],
            editors: Vec::new(),
            extracted_ids: Default::default(),
            resource_category: ResourceCategory::Book,
        };

        let mut cv_book = CandidateVersion {
            version_id: "openlibrary:OL12345W".to_string(),
            work_id: None,
            version_type: "BOOK_FORMAL".to_string(),
            label: "Academic Press 1983".to_string(),
            title: "Theory of Optimal Experiments".to_string(),
            normalized_title: "theory of optimal experiments".to_string(),
            authors: norm_book.authors.clone(),
            year: Some(1983),
            alt_years: vec![1983],
            date_type: Some("print".to_string()),
            date_raw: Some("1983".to_string()),
            date_precision: "year".to_string(),
            venue: None,
            track: None,
            volume: None,
            number: None,
            pages: None,
            article_number: None,
            publisher: Some("Elsevier".to_string()),
            alt_publishers: vec!["Elsevier".to_string()],
            isbn: None,
            editors: Vec::new(),
            doi: None,
            arxiv_id: None,
            arxiv_version: None,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: None,
            score: 1.0,
            match_track: "TITLE_PATH".to_string(),
            source_role: SourceRole::Registry,
            evidence_ids: Vec::new(),
        };

        let req = vec![
            "title".to_string(),
            "author".to_string(),
            "year".to_string(),
            "venue".to_string(),
        ];
        let summary_book = verify_entry_fields(
            &raw_fields,
            &norm_book,
            Some(&cv_book),
            Some(&cv_book),
            &BTreeMap::new(),
            false,
            Some(&req),
        );
        assert!(
            summary_book.incorrect_fields.is_empty(),
            "2012 later edition/e-book of a 1983 book MUST NOT be flagged as wrong year! got: {:?}",
            summary_book.incorrect_fields
        );

        // Conversely, if it's a JOURNAL_FORMAL paper, 2012 vs 1983 MUST still be flagged as Incorrect!
        let mut norm_paper = norm_book;
        norm_paper.resource_category = ResourceCategory::JournalPaper;
        norm_paper
            .normalized_fields
            .insert("journal".to_string(), "Annals of Statistics".to_string());
        raw_fields.insert("journal".to_string(), "Annals of Statistics".to_string());
        cv_book.version_type = "JOURNAL_FORMAL".to_string();
        cv_book.venue = Some("Annals of Statistics".to_string());

        let summary_paper = verify_entry_fields(
            &raw_fields,
            &norm_paper,
            Some(&cv_book),
            Some(&cv_book),
            &BTreeMap::new(),
            false,
            Some(&req),
        );
        assert_eq!(summary_paper.incorrect_fields, vec!["year".to_string()]);
    }

    #[test]
    fn collective_dynamics_article_code_a28_and_ojs_url_pass_without_false_positive() {
        let mut raw_fields = BTreeMap::new();
        raw_fields.insert("title".to_string(), "Pedestrian Dynamics in Crowds".to_string());
        raw_fields.insert("author".to_string(), "Doe, John".to_string());
        raw_fields.insert("journal".to_string(), "Collective Dynamics".to_string());
        raw_fields.insert("year".to_string(), "2020".to_string());
        raw_fields.insert("pages".to_string(), "17--24".to_string());
        raw_fields.insert(
            "url".to_string(),
            "https://collective-dynamics.eu/index.php/cod/article/view/A28/40".to_string(),
        );

        let mut norm_fields = raw_fields.clone();
        norm_fields.insert("pages".to_string(), "17-24".to_string());
        let norm = NormalizedEntryData {
            normalized_fields: norm_fields,
            authors: vec![AuthorName {
                raw: "Doe, John".to_string(),
                family: "Doe".to_string(),
                given: "John".to_string(),
                normalized_full: "john doe".to_string(),
                initials: "j".to_string(),
                is_institution: false,
                is_others: false,
            }],
            editors: Vec::new(),
            extracted_ids: Default::default(),
            resource_category: ResourceCategory::JournalPaper,
        };

        let cv = CandidateVersion {
            version_id: "doi:10.17815/cd.2020.28".to_string(),
            work_id: None,
            version_type: "JOURNAL_FORMAL".to_string(),
            label: "Collective Dynamics 2020".to_string(),
            title: "Pedestrian Dynamics in Crowds".to_string(),
            normalized_title: "pedestrian dynamics in crowds".to_string(),
            authors: norm.authors.clone(),
            year: Some(2020),
            alt_years: vec![2020],
            date_type: Some("print".to_string()),
            date_raw: Some("2020".to_string()),
            date_precision: "year".to_string(),
            venue: Some("Collective Dynamics".to_string()),
            track: Some("Journal".to_string()),
            volume: Some("5".to_string()),
            number: None,
            pages: Some("A28".to_string()),
            article_number: None,
            publisher: None,
            alt_publishers: Vec::new(),
            isbn: None,
            editors: Vec::new(),
            doi: Some("10.17815/cd.2020.28".to_string()),
            arxiv_id: None,
            arxiv_version: None,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: Some("https://doi.org/10.17815/cd.2020.28".to_string()),
            score: 1.0,
            match_track: "ID_PATH".to_string(),
            source_role: SourceRole::Registry,
            evidence_ids: Vec::new(),
        };

        let req = vec![
            "title".to_string(),
            "author".to_string(),
            "year".to_string(),
            "venue".to_string(),
        ];
        let summary = verify_entry_fields(
            &raw_fields,
            &norm,
            Some(&cv),
            Some(&cv),
            &BTreeMap::new(),
            false,
            Some(&req),
        );
        assert!(
            summary.incorrect_fields.is_empty(),
            "A28 article ID + OJS journal URL must NOT trigger false errors! got: {:?}",
            summary.incorrect_fields
        );
    }

    #[test]
    fn repository_containers_lncs_series_editor_fallback_and_roman_volumes_pass_cleanly() {
        // 1. #19 planck1917satz: Paratext commentary subtitle (`: Einleitung und Inhaltsübersicht`) MUST NOT match primary paper!
        assert!(crate::normalize::has_unmatched_paratext_subtitle(
            "Über einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie",
            "Über einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie : Einleitung und Inhaltsübersicht"
        ));
        assert!(!crate::normalize::titles_match_with_optional_subtitle(
            "Über einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie",
            "Über einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie : Einleitung und Inhaltsübersicht"
        ));
        // Normal substantive subtitle omitted by database still matches!
        assert!(crate::normalize::titles_match_with_optional_subtitle(
            "Designing for interest and novelty: Motivating design agents",
            "Designing for Interest and Novelty"
        ));
        assert!(is_generic_series_or_repository_container(
            "Publication Server (Berlin-Brandenburg Academy of Sciences and Humanities)"
        ));
        assert!(is_generic_series_or_repository_container(
            "Lecture Notes in Computer Science"
        ));
        assert!(is_generic_series_or_repository_container(
            "ePrints Soton (University of Southampton)"
        ));
        assert!(!is_generic_series_or_repository_container(
            "Sitzungberichte der Koniglich Preussischen Akademie der Wissenschaften"
        ));
        assert!(!is_generic_series_or_repository_container(
            "Proceedings of the CHI Conference on Human Factors in Computing Systems"
        ));

        // 2. Journal subtitle & NLM format equivalence (`Physical Review E—Statistical...` <-> `Physical Review E`)
        assert!(venues_equivalent(
            "Physical Review E—Statistical, Nonlinear, and Soft Matter Physics",
            "Physical Review E"
        ));
        assert!(venues_equivalent(
            "Physical Review E",
            "Physical review. E, Statistical physics, plasmas, fluids, and related interdisciplinary topics"
        ));
        assert!(venues_equivalent(
            "Simul. Notes Eur.",
            "SNE Simulation Notes Europe"
        ));

        // 3. Roman numeral volume `56` <-> `LVI` and slash issue `3-4` <-> `3/4`
        assert_eq!(clean_vol_issue_token("LVI"), "56");
        assert_eq!(clean_vol_issue_token("3/4"), "3-4");

        // 4. `@incollection` with separate `author` and `editor` + multi-ISBN (`print,ebook`) + 1989 vs 1996 edition year
        let mut raw_fields = BTreeMap::new();
        raw_fields.insert("title".to_string(), "Fokker-Planck Equation".to_string());
        raw_fields.insert("author".to_string(), "Risken, Hannes".to_string());
        raw_fields.insert("editor".to_string(), "Meyers, Robert A.".to_string());
        raw_fields.insert(
            "booktitle".to_string(),
            "The Fokker-Planck Equation: Methods of Solution and Applications".to_string(),
        );
        raw_fields.insert("year".to_string(), "1989".to_string());
        raw_fields.insert("isbn".to_string(), "978-3-540-77074-9".to_string());

        let norm = NormalizedEntryData {
            normalized_fields: raw_fields.clone(),
            authors: vec![AuthorName {
                raw: "Risken, Hannes".to_string(),
                family: "Risken".to_string(),
                given: "Hannes".to_string(),
                normalized_full: "hannes risken".to_string(),
                initials: "h".to_string(),
                is_institution: false,
                is_others: false,
            }],
            editors: vec![AuthorName {
                raw: "Meyers, Robert A.".to_string(),
                family: "Meyers".to_string(),
                given: "Robert A.".to_string(),
                normalized_full: "robert a meyers".to_string(),
                initials: "ra".to_string(),
                is_institution: false,
                is_others: false,
            }],
            extracted_ids: Default::default(),
            resource_category: ResourceCategory::BookChapter,
        };

        let cv = CandidateVersion {
            version_id: "doi:10.1007/978-3-642-61544-3_4".to_string(),
            work_id: None,
            version_type: "BOOK_CHAPTER_FORMAL".to_string(),
            label: "Springer 1996".to_string(),
            title: "Fokker-Planck Equation".to_string(),
            normalized_title: "fokker planck equation".to_string(),
            authors: norm.authors.clone(),
            year: Some(1996),
            alt_years: vec![1996],
            date_type: Some("print".to_string()),
            date_raw: Some("1996".to_string()),
            date_precision: "year".to_string(),
            venue: Some(
                "The Fokker-Planck Equation: Methods of Solution and Applications".to_string(),
            ),
            track: None,
            volume: None,
            number: None,
            pages: Some("63".to_string()),
            article_number: None,
            publisher: Some("Springer".to_string()),
            alt_publishers: vec!["Springer".to_string()],
            isbn: Some("9783540770732,9783540770749".to_string()),
            editors: Vec::new(), // Empty upstream `editors` MUST NOT fall back to `cv.authors`!
            doi: Some("10.1007/978-3-642-61544-3_4".to_string()),
            arxiv_id: None,
            arxiv_version: None,
            acl_id: None,
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: Some("https://doi.org/10.1007/978-3-642-61544-3_4".to_string()),
            score: 1.0,
            match_track: "TITLE_PATH".to_string(),
            source_role: SourceRole::Registry,
            evidence_ids: Vec::new(),
        };

        raw_fields.insert("pages".to_string(), "63--95".to_string());
        let req = vec![
            "title".to_string(),
            "author".to_string(),
            "year".to_string(),
            "venue".to_string(),
        ];
        let summary = verify_entry_fields(
            &raw_fields,
            &norm,
            Some(&cv),
            Some(&cv),
            &BTreeMap::new(),
            false,
            Some(&req),
        );
        assert!(
            summary.incorrect_fields.is_empty(),
            "editor fallback, 1989 vs 1996 book edition year, multi-ISBN, and start-page-only ref must ALL pass! got: {:?}",
            summary.incorrect_fields
        );
    }
}
