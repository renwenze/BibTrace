//! Stage-3 Lossless Surgical BibTeX Errata Rewriter & Process Formatter (`errata.rs`).
//!
//! Operates strictly on the original `.bib` line spans (`start_line..=end_line`):
//! - Preserves 100% of `%` comments, `@string` macros, `@preamble` directives, original `BibKey`s,
//!   and unmodified entries/fields verbatim.
//! - Applies ONLY Official-Source-Backed edits explicitly confirmed by the user in Stage 3,
//!   or direct user-authored LaTeX/BibTeX overrides (`MANUAL_BIBTEX`).

use crate::ingest::{decode_bib_bytes, parse_bibtex_bytes};
use crate::models::{CandidateVersion, EntryVerificationResult, FieldStatus};
use crate::normalize::sanitize_canonical_venue_name;
use anyhow::Result;
use std::collections::BTreeSet;

/// Formats a plain-text field value safely for BibTeX `{...}` wrapping.
fn format_bibtex_field_value(field: &str, val: &str) -> String {
    let trimmed = val.trim();
    match field {
        "pages" => {
            // Standardize single hyphen numeric page ranges (`101-112`) to LaTeX en-dash (`101--112`)
            if !trimmed.contains("--") {
                if let Some((a, b)) = trimmed.split_once('-') {
                    let at = a.trim();
                    let bt = b.trim();
                    if !at.is_empty()
                        && !bt.is_empty()
                        && at.chars().all(|c| c.is_ascii_alphanumeric())
                        && bt.chars().all(|c| c.is_ascii_alphanumeric())
                    {
                        return format!("{}--{}", at, bt);
                    }
                }
            }
            trimmed.to_string()
        }
        "doi" => trimmed
            .trim_start_matches("https://doi.org/")
            .trim_start_matches("http://doi.org/")
            .trim_start_matches("https://dx.doi.org/")
            .trim()
            .to_string(),
        "journal" | "booktitle" => escape_unescaped_ampersand(&sanitize_canonical_venue_name(trimmed)),
        "publisher" => escape_unescaped_ampersand(trimmed),
        "title" => protect_bibtex_title_acronyms(&escape_unescaped_ampersand(trimmed)),
        _ => trimmed.to_string(),
    }
}

fn escape_unescaped_ampersand(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev = '\0';
    for ch in s.chars() {
        if ch == '&' && prev != '\\' {
            out.push_str("\\&");
        } else {
            out.push(ch);
        }
        prev = ch;
    }
    out
}

/// Wraps uppercase acronyms / camel-case words (e.g. `LLM`, `3D`, `ResNet`, `PNAS`) in `{...}`
/// so BibTeX styles (`plain`, `IEEEtran`, `unsrt`) do not lowercase them.
fn protect_bibtex_title_acronyms(title: &str) -> String {
    if title.contains('{') && title.contains('}') {
        return title.to_string();
    }
    title
        .split_whitespace()
        .enumerate()
        .map(|(idx, word)| {
            let core: String = word.chars().filter(|c| c.is_alphabetic()).collect();
            let upper_cnt = core.chars().filter(|c| c.is_uppercase()).count();
            let needs_brace = upper_cnt >= 2 || (idx > 0 && upper_cnt == 1 && core.len() > 1);
            if needs_brace {
                format!("{{{}}}", word)
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_existing_ordered_fields(entry: &EntryVerificationResult) -> Vec<(String, String)> {
    // Parse the single entry block to recover original field order & raw values
    if let Ok(parsed) = parse_bibtex_bytes(entry.raw_bibtex.as_bytes(), Some("UTF-8")) {
        if let Some(first) = parsed.entries.first() {
            if !first.raw_fields.is_empty() {
                // Sort in approximate raw occurrence order inside `entry.raw_bibtex`
                let lower_raw = entry.raw_bibtex.to_ascii_lowercase();
                let mut pairs: Vec<(usize, String, String)> = first
                    .raw_fields
                    .iter()
                    .filter(|(k, _)| !k.starts_with('_'))
                    .map(|(k, v)| {
                        let pos = lower_raw
                            .find(&format!("{}", k.to_ascii_lowercase()))
                            .unwrap_or(usize::MAX);
                        (pos, k.clone(), v.clone())
                    })
                    .collect();
                pairs.sort_by_key(|x| x.0);
                return pairs.into_iter().map(|(_, k, v)| (k, v)).collect();
            }
        }
    }
    entry
        .raw_fields
        .iter()
        .filter(|(k, _)| !k.starts_with('_'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn detect_entry_indent(raw_bibtex: &str) -> String {
    for line in raw_bibtex.lines().skip(1) {
        let trimmed = line.trim_start();
        if !trimmed.is_empty() && !trimmed.starts_with('}') {
            let ws_len = line.len() - trimmed.len();
            if ws_len > 0 && ws_len <= 8 {
                return line[..ws_len].to_string();
            }
        }
    }
    "  ".to_string()
}

fn assemble_bibtex_entry(
    entry_type: &str,
    bibkey: &str,
    ordered_fields: &[(String, String)],
    indent: &str,
) -> String {
    let mut lines = Vec::with_capacity(ordered_fields.len() + 2);
    lines.push(format!("@{}{{{},", entry_type, bibkey));
    for (idx, (k, v)) in ordered_fields.iter().enumerate() {
        let comma = if idx + 1 < ordered_fields.len() { "," } else { "" };
        lines.push(format!("{}{} = {{{}}}{}", indent, k, v, comma));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

/// Resolves the official verified value for a specific field on `entry`, returning `None` if no
/// authoritative reference value exists (guaranteeing we NEVER invent empty/unverified replacements).
pub fn official_replacement_for_field(
    entry: &EntryVerificationResult,
    field_name: &str,
) -> Option<(String, String)> {
    let cited_cv = entry
        .cited_version_id
        .as_ref()
        .and_then(|cid| entry.versions.iter().find(|v| &v.version_id == cid))
        .or_else(|| entry.versions.first());

    let target_key = if field_name == "venue" {
        if entry.raw_entry_type.eq_ignore_ascii_case("inproceedings")
            || entry.raw_entry_type.eq_ignore_ascii_case("conference")
            || entry.raw_entry_type.eq_ignore_ascii_case("incollection")
        {
            "booktitle"
        } else {
            "journal"
        }
    } else {
        field_name
    };

    if let Some(fc) = entry
        .fields
        .iter()
        .find(|f| f.field == field_name || f.field == target_key)
    {
        if matches!(fc.status, FieldStatus::Match | FieldStatus::Equivalent) {
            return None;
        }
        if let Some(val) = fc
            .reference_value
            .as_deref()
            .or(fc.suggestion.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "—")
        {
            return Some((
                target_key.to_string(),
                format_bibtex_field_value(target_key, val),
            ));
        }
    }

    let cv = cited_cv?;
    let raw_opt: Option<String> = match target_key {
        "title" => Some(cv.title.clone()).filter(|s| !s.is_empty()),
        "author" if !cv.authors.is_empty() => Some(
            cv.authors
                .iter()
                .map(|a| {
                    if a.given.is_empty() || a.is_institution {
                        a.family.clone()
                    } else {
                        format!("{}, {}", a.family, a.given)
                    }
                })
                .collect::<Vec<_>>()
                .join(" and "),
        ),
        "year" => cv.year.map(|y| y.to_string()),
        "journal" | "booktitle" => cv.venue.clone(),
        "volume" => cv.volume.clone(),
        "number" => cv.number.clone(),
        "pages" => cv.pages.clone().or_else(|| cv.article_number.clone()),
        "publisher" => cv.publisher.clone(),
        "doi" => cv.doi.clone(),
        "url" => cv.canonical_url.clone(),
        _ => None,
    };

    raw_opt
        .filter(|s| !s.trim().is_empty())
        .map(|v| (target_key.to_string(), format_bibtex_field_value(target_key, &v)))
}

fn rewrite_entry_from_candidate(
    entry: &EntryVerificationResult,
    cv: &CandidateVersion,
    strip_preprint_tags: bool,
) -> String {
    let indent = detect_entry_indent(&entry.raw_bibtex);
    let mut existing = extract_existing_ordered_fields(entry);

    let new_entry_type = match cv.version_type.as_str() {
        "JOURNAL_FORMAL" => "article",
        "CONFERENCE_FORMAL" | "WORKSHOP" => "inproceedings",
        "BOOK_FORMAL" => "book",
        "BOOK_CHAPTER_FORMAL" => "incollection",
        _ => entry.raw_entry_type.as_str(),
    };

    if strip_preprint_tags {
        existing.retain(|(k, _)| {
            !matches!(
                k.to_ascii_lowercase().as_str(),
                "eprint" | "archiveprefix" | "primaryclass" | "journal" | "booktitle"
            )
        });
    }

    let venue_key = if new_entry_type == "inproceedings" || new_entry_type == "incollection" {
        "booktitle"
    } else {
        "journal"
    };

    let mut updates: Vec<(String, String)> = Vec::new();
    if !cv.title.trim().is_empty() {
        updates.push(("title".to_string(), format_bibtex_field_value("title", &cv.title)));
    }
    if !cv.authors.is_empty() {
        let auth_str = cv
            .authors
            .iter()
            .map(|a| {
                if a.given.is_empty() || a.is_institution {
                    a.family.clone()
                } else {
                    format!("{}, {}", a.family, a.given)
                }
            })
            .collect::<Vec<_>>()
            .join(" and ");
        updates.push(("author".to_string(), auth_str));
    }
    if let Some(vn) = cv.venue.as_deref().filter(|s| !s.trim().is_empty()) {
        if new_entry_type != "book" {
            updates.push((venue_key.to_string(), format_bibtex_field_value(venue_key, vn)));
        }
    }
    if let Some(y) = cv.year {
        updates.push(("year".to_string(), y.to_string()));
    }
    if let Some(vol) = cv.volume.as_deref().filter(|s| !s.trim().is_empty()) {
        updates.push(("volume".to_string(), vol.trim().to_string()));
    }
    if let Some(num) = cv.number.as_deref().filter(|s| !s.trim().is_empty()) {
        updates.push(("number".to_string(), num.trim().to_string()));
    }
    if let Some(pg) = cv
        .pages
        .as_deref()
        .or(cv.article_number.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        updates.push(("pages".to_string(), format_bibtex_field_value("pages", pg)));
    }
    if let Some(pub_s) = cv.publisher.as_deref().filter(|s| !s.trim().is_empty()) {
        updates.push(("publisher".to_string(), format_bibtex_field_value("publisher", pub_s)));
    }
    if let Some(doi) = cv.doi.as_deref().filter(|s| !s.trim().is_empty()) {
        updates.push(("doi".to_string(), format_bibtex_field_value("doi", doi)));
    }

    for (uk, uv) in updates {
        if let Some(slot) = existing
            .iter_mut()
            .find(|(ek, _)| ek.eq_ignore_ascii_case(&uk))
        {
            slot.1 = uv;
        } else {
            existing.push((uk, uv));
        }
    }

    assemble_bibtex_entry(new_entry_type, &entry.bibkey, &existing, &indent)
}

/// Computes the resulting single-entry BibTeX block after applying `entry.errata_state`.
/// Returns `None` when the entry was marked for deletion (`DELETE_ENTRY` or `MERGE_DUPLICATE_DELETE`).
pub fn render_entry_corrected_bibtex(entry: &EntryVerificationResult) -> Option<String> {
    let st = &entry.errata_state;
    if matches!(st.mode.as_str(), "DELETE_ENTRY" | "MERGE_DUPLICATE_DELETE") {
        return None;
    }
    // Highest priority: direct user-authored LaTeX/BibTeX replacement!
    if st.mode == "MANUAL_BIBTEX" {
        if let Some(custom) = st.custom_bibtex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(custom.to_string());
        }
    }
    if !st.handled || matches!(st.mode.as_str(), "" | "NONE" | "KEEP_ORIGINAL") {
        return Some(entry.raw_bibtex.clone());
    }

    match st.mode.as_str() {
        "APPLY_FIELDS" => {
            if st.accepted_fields.is_empty() {
                return Some(entry.raw_bibtex.clone());
            }
            let indent = detect_entry_indent(&entry.raw_bibtex);
            let mut ordered = extract_existing_ordered_fields(entry);
            let mut changed = false;
            for f in &st.accepted_fields {
                if let Some((target_k, official_v)) = official_replacement_for_field(entry, f) {
                    if let Some(slot) = ordered
                        .iter_mut()
                        .find(|(ek, _)| ek.eq_ignore_ascii_case(&target_k))
                    {
                        slot.1 = official_v;
                    } else {
                        ordered.push((target_k, official_v));
                    }
                    changed = true;
                }
            }
            if !changed {
                return Some(entry.raw_bibtex.clone());
            }
            Some(assemble_bibtex_entry(
                &entry.raw_entry_type,
                &entry.bibkey,
                &ordered,
                &indent,
            ))
        }
        "UPGRADE_FORMAL" => {
            let target_vid = st
                .target_version_id
                .as_deref()
                .or(entry.formal_version_id.as_deref())
                .or(entry.preferred_version_id.as_deref());
            if let Some(vid) = target_vid {
                if let Some(cv) = entry
                    .versions
                    .iter()
                    .find(|v| v.version_id == vid && v.version_type != "PREPRINT")
                {
                    return Some(rewrite_entry_from_candidate(entry, cv, true));
                }
            }
            Some(entry.raw_bibtex.clone())
        }
        "SELECT_CANDIDATE" => {
            if let Some(vid) = st.target_version_id.as_deref() {
                if let Some(cv) = entry.versions.iter().find(|v| v.version_id == vid) {
                    return Some(rewrite_entry_from_candidate(
                        entry,
                        cv,
                        cv.version_type != "PREPRINT",
                    ));
                }
            }
            Some(entry.raw_bibtex.clone())
        }
        _ => Some(entry.raw_bibtex.clone()),
    }
}

/// Reconstructs the entire `.bib` file losslessly from `raw_bytes` + Stage-3 `entries` errata decisions:
/// preserves all `%` comments, `@string`, `@preamble`, blank lines, and untouched entries byte-for-byte.
pub fn render_full_corrected_bib_file(
    raw_bytes: &[u8],
    file_encoding: &str,
    entries: &[EntryVerificationResult],
) -> Result<String> {
    let (source_text, _) = decode_bib_bytes(raw_bytes, Some(file_encoding))?;
    let uses_crlf = source_text.contains("\r\n");
    let nl = if uses_crlf { "\r\n" } else { "\n" };

    let raw_lines: Vec<&str> = source_text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let total_lines = raw_lines.len();

    let mut sorted_entries: Vec<&EntryVerificationResult> = entries
        .iter()
        .filter(|e| e.start_line >= 1 && e.end_line >= e.start_line && e.end_line <= total_lines)
        .collect();
    sorted_entries.sort_by_key(|e| (e.start_line, e.ordinal));

    let mut out_chunks: Vec<String> = Vec::new();
    let mut cur_line = 1usize; // 1-based line cursor

    for e in sorted_entries {
        if e.start_line < cur_line {
            continue;
        }
        // Emit untouched gap lines before this entry
        while cur_line < e.start_line {
            out_chunks.push(raw_lines[cur_line - 1].to_string());
            cur_line += 1;
        }

        let is_unmodified = !e.errata_state.handled
            || matches!(e.errata_state.mode.as_str(), "" | "NONE" | "KEEP_ORIGINAL");

        if is_unmodified {
            for ln in e.start_line..=e.end_line {
                out_chunks.push(raw_lines[ln - 1].to_string());
            }
            cur_line = e.end_line + 1;
        } else if let Some(replacement_block) = render_entry_corrected_bibtex(e) {
            for rline in replacement_block.lines() {
                out_chunks.push(rline.to_string());
            }
            cur_line = e.end_line + 1;
        } else {
            // Deleted entry (`DELETE_ENTRY` or `MERGE_DUPLICATE_DELETE`): skip `start_line..=end_line`
            // and consume at most one immediately following blank line to avoid double blank gaps.
            cur_line = e.end_line + 1;
            if cur_line <= total_lines && raw_lines[cur_line - 1].trim().is_empty() {
                cur_line += 1;
            }
        }
    }

    while cur_line <= total_lines {
        out_chunks.push(raw_lines[cur_line - 1].to_string());
        cur_line += 1;
    }

    Ok(out_chunks.join(nl))
}

/// Generates a concise Stage-3 human errata process summary line for statistical PDF/HTML reports.
pub fn describe_entry_errata_process(entry: &EntryVerificationResult, en: bool) -> Option<String> {
    let st = &entry.errata_state;
    if !st.handled {
        return None;
    }
    let summary = match st.mode.as_str() {
        "APPLY_FIELDS" => {
            if st.accepted_fields.is_empty() {
                if en {
                    "Stage-3 Errata: Kept original fields unchanged".to_string()
                } else {
                    "人工勘误记录：未勾选字段替换，保留原条目内容".to_string()
                }
            } else {
                let flist = st.accepted_fields.join(", ");
                if en {
                    format!("Stage-3 Errata: Accepted official corrections for [{}]", flist)
                } else {
                    format!("人工勘误记录：已接受官方核实修正/补充字段 [{}]", flist)
                }
            }
        }
        "UPGRADE_FORMAL" => {
            let vlabel = st
                .target_version_id
                .as_deref()
                .or(entry.formal_version_id.as_deref())
                .and_then(|vid| entry.versions.iter().find(|v| v.version_id == vid))
                .map(|v| v.label.clone())
                .or_else(|| st.target_version_id.clone())
                .unwrap_or_else(|| "Formal Edition".to_string());
            if en {
                format!("Stage-3 Errata: Upgraded preprint to formal publication ({})", vlabel)
            } else {
                format!("人工勘误记录：确认升级为正式发表版（{}）", vlabel)
            }
        }
        "SELECT_CANDIDATE" => {
            let vlabel = st
                .target_version_id
                .as_deref()
                .and_then(|vid| entry.versions.iter().find(|v| v.version_id == vid))
                .map(|v| format!("{} ({})", v.label, v.version_id))
                .or_else(|| st.target_version_id.clone())
                .unwrap_or_else(|| "Selected Candidate".to_string());
            if en {
                format!("Stage-3 Errata: Disambiguated and adopted candidate [{}]", vlabel)
            } else {
                format!("人工勘误记录：人工消歧采信候选版本 [{}]", vlabel)
            }
        }
        "MERGE_DUPLICATE_DELETE" => {
            let target_k = st.merged_into_bibkey.as_deref().unwrap_or("primary entry");
            let same_key = target_k == entry.bibkey;
            if same_key {
                if en {
                    format!(
                        "Stage-3 Errata: Merged duplicate with identical BibKey `{}` (redundant block removed; no .tex change required)",
                        target_k
                    )
                } else {
                    format!(
                        "人工勘误记录：已接受同名重复项合并（保留同名 BibKey `{}`，已移除本冗余条目，.tex 正文引用无需修改）",
                        target_k
                    )
                }
            } else if en {
                format!(
                    "Stage-3 Errata: Merged into `{}` and removed `{}` from .bib -> replace \\cite{{{}}} with \\cite{{{}}} in .tex",
                    target_k, entry.bibkey, entry.bibkey, target_k
                )
            } else {
                format!(
                    "人工勘误记录：已合并保留 `{}` 并从 .bib 移除本条 -> 请在 .tex 正文中将 \\cite{{{}}} 替换为 \\cite{{{}}}",
                    target_k, entry.bibkey, target_k
                )
            }
        }
        "DELETE_ENTRY" => {
            if en {
                format!(
                    "Stage-3 Errata: Confirmed removal of `{}` from exported .bib -> check and remove \\cite{{{}}} in .tex",
                    entry.bibkey, entry.bibkey
                )
            } else {
                format!(
                    "人工勘误记录：已确认从导出 .bib 中删去 `{}`（请同步检查并移除 .tex 正文中的 \\cite{{{}}}）",
                    entry.bibkey, entry.bibkey
                )
            }
        }
        "MANUAL_BIBTEX" => {
            if en {
                "Stage-3 Errata: Manually edited / replaced raw LaTeX BibTeX block".to_string()
            } else {
                "人工勘误记录：人工直接编辑替换了 LaTeX / BibTeX 原文".to_string()
            }
        }
        "KEEP_ORIGINAL" => {
            if en {
                "Stage-3 Errata: Confirmed keeping original BibTeX entry unchanged".to_string()
            } else {
                "人工勘误记录：人工确认保留原始 BibTeX 条目不动".to_string()
            }
        }
        _ => return None,
    };

    if let Some(note) = st.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if en {
            Some(format!("{} (Note: {})", summary, note))
        } else {
            Some(format!("{}（备注：{}）", summary, note))
        }
    } else {
        Some(summary)
    }
}

/// Summary counters of Stage-3 human errata actions across a run snapshot.
#[derive(Debug, Clone, Default)]
pub struct ErrataProcessStats {
    pub handled_total: usize,
    pub field_fixed_cnt: usize,
    pub upgraded_formal_cnt: usize,
    pub disambiguated_cnt: usize,
    pub merged_deleted_cnt: usize,
    pub deleted_cnt: usize,
    pub manual_bibtex_cnt: usize,
    pub kept_original_cnt: usize,
    pub unhandled_issue_cnt: usize,
}

pub fn compute_errata_process_stats(entries: &[EntryVerificationResult]) -> ErrataProcessStats {
    let mut st = ErrataProcessStats::default();
    let mut seen_handled: BTreeSet<&str> = BTreeSet::new();
    for e in entries {
        if e.errata_state.handled {
            seen_handled.insert(e.entry_id.as_str());
            st.handled_total += 1;
            match e.errata_state.mode.as_str() {
                "APPLY_FIELDS" if !e.errata_state.accepted_fields.is_empty() => {
                    st.field_fixed_cnt += 1
                }
                "APPLY_FIELDS" => st.kept_original_cnt += 1,
                "UPGRADE_FORMAL" => st.upgraded_formal_cnt += 1,
                "SELECT_CANDIDATE" => st.disambiguated_cnt += 1,
                "MERGE_DUPLICATE_DELETE" => st.merged_deleted_cnt += 1,
                "DELETE_ENTRY" => st.deleted_cnt += 1,
                "MANUAL_BIBTEX" => st.manual_bibtex_cnt += 1,
                "KEEP_ORIGINAL" => st.kept_original_cnt += 1,
                _ => {}
            }
        } else if e.eval_bucket != crate::models::EvaluationBucket::Pass {
            st.unhandled_issue_cnt += 1;
        }
    }
    st
}

/// Actionable checklist of `.tex` `\cite{...}` updates required after Stage-3 `.bib` errata
/// (distinguishing different-key duplicate merges that require `.tex` key replacement from
/// identical-key duplicate merges that require zero `.tex` edits!).
#[derive(Debug, Clone, Default)]
pub struct TexCitationImpactSummary {
    /// `(ordinal, old_bibkey, new_bibkey)` where `old_bibkey` is no longer present in exported `.bib`
    pub key_replacements: Vec<(usize, String, String)>,
    /// Number of merged duplicate entries whose `BibKey` is identical to the kept entry (zero `.tex` impact)
    pub same_key_merges_count: usize,
    /// `(ordinal, deleted_bibkey)` deleted without a replacement entry keeping that `BibKey`
    pub unmapped_deletions: Vec<(usize, String)>,
}

fn extract_bibkey_from_raw_block(raw_block: &str) -> Option<String> {
    if let Ok(parsed) = parse_bibtex_bytes(raw_block.as_bytes(), Some("UTF-8")) {
        if let Some(first) = parsed.entries.first() {
            let k = first.bibkey.trim();
            if !k.is_empty() && !k.starts_with("__") {
                return Some(k.to_string());
            }
        }
    }
    None
}

pub fn compute_tex_citation_impact(entries: &[EntryVerificationResult]) -> TexCitationImpactSummary {
    // 1. Collect all BibKeys that survive in the exported corrected `.bib`
    let mut surviving_keys: BTreeSet<String> = BTreeSet::new();
    let mut manual_renames: Vec<(usize, String, String)> = Vec::new();

    for e in entries {
        let mode = if e.errata_state.handled {
            e.errata_state.mode.as_str()
        } else {
            "NONE"
        };
        match mode {
            "MERGE_DUPLICATE_DELETE" | "DELETE_ENTRY" => {}
            "MANUAL_BIBTEX" => {
                if let Some(cb) = e.errata_state.custom_bibtex.as_deref() {
                    if let Some(new_k) = extract_bibkey_from_raw_block(cb) {
                        surviving_keys.insert(new_k.clone());
                        if new_k != e.bibkey {
                            manual_renames.push((e.ordinal, e.bibkey.clone(), new_k));
                        }
                        continue;
                    }
                }
                surviving_keys.insert(e.bibkey.clone());
            }
            _ => {
                surviving_keys.insert(e.bibkey.clone());
            }
        }
    }

    let mut out = TexCitationImpactSummary::default();
    for (ord, old_k, new_k) in manual_renames {
        if !surviving_keys.contains(&old_k) {
            out.key_replacements.push((ord, old_k, new_k));
        }
    }

    for e in entries {
        if !e.errata_state.handled {
            continue;
        }
        match e.errata_state.mode.as_str() {
            "MERGE_DUPLICATE_DELETE" => {
                let target_k = e
                    .errata_state
                    .merged_into_bibkey
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(tk) = target_k {
                    if tk == e.bibkey || surviving_keys.contains(&e.bibkey) {
                        out.same_key_merges_count += 1;
                    } else {
                        out.key_replacements
                            .push((e.ordinal, e.bibkey.clone(), tk.to_string()));
                    }
                } else if !surviving_keys.contains(&e.bibkey) {
                    out.unmapped_deletions.push((e.ordinal, e.bibkey.clone()));
                }
            }
            "DELETE_ENTRY" => {
                if !surviving_keys.contains(&e.bibkey) {
                    out.unmapped_deletions.push((e.ordinal, e.bibkey.clone()));
                }
            }
            _ => {}
        }
    }

    out.key_replacements.sort_by_key(|x| x.0);
    out.unmapped_deletions.sort_by_key(|x| x.0);
    out
}
