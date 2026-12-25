use crate::models::DirectiveBlock;
use anyhow::{anyhow, Result};
use encoding_rs::{Encoding, GB18030, UTF_8, WINDOWS_1252};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct ParsedBibEntry {
    pub ordinal: usize,
    pub bibkey: String,
    pub raw_entry_type: String,
    pub start_line: usize,
    pub end_line: usize,
    pub raw_bibtex: String,
    pub parse_ok: bool,
    pub parse_errors: Vec<String>,
    pub raw_fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct IngestOutput {
    pub sha256: String,
    pub encoding: String,
    pub scanned_blocks: usize,
    pub directive_count: usize,
    pub unparsed_segment_count: usize,
    pub directives: Vec<DirectiveBlock>,
    pub entries: Vec<ParsedBibEntry>,
    pub warnings: Vec<String>,
}

/// Decodes raw bytes safely without running TeX or following file includes.
/// Defaults to UTF-8; falls back or uses user-specified encoding on decode error.
pub fn decode_bib_bytes(bytes: &[u8], requested_encoding: Option<&str>) -> Result<(String, String)> {
    if let Some(enc_name) = requested_encoding {
        if !enc_name.eq_ignore_ascii_case("utf-8") && !enc_name.eq_ignore_ascii_case("auto") {
            let enc = Encoding::for_label(enc_name.as_bytes())
                .ok_or_else(|| anyhow!("Unsupported encoding: {}", enc_name))?;
            let (cow, _, had_errors) = enc.decode(bytes);
            if had_errors {
                return Err(anyhow!(
                    "ENCODING_DECODE_FAILED: Could not cleanly decode bytes as {}",
                    enc.name()
                ));
            }
            return Ok((cow.into_owned(), enc.name().to_string()));
        }
    }

    // Strip UTF-8 BOM if present
    let payload = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    };

    if let Ok(s) = std::str::from_utf8(payload) {
        return Ok((s.to_string(), UTF_8.name().to_string()));
    }

    // If requested_encoding is explicitly Some("UTF-8"), return an error prompting encoding selection
    if requested_encoding
        .map(|e| e.eq_ignore_ascii_case("utf-8"))
        .unwrap_or(false)
    {
        return Err(anyhow!(
            "UTF8_DECODE_FAILED: File contains non-UTF-8 bytes; please select encoding (e.g., GB18030 or Windows-1252)."
        ));
    }

    // Auto-fallback check: try GB18030 first (handles Chinese .bib files), then Windows-1252
    let (gb_str, _, gb_err) = GB18030.decode(payload);
    if !gb_err {
        return Ok((gb_str.into_owned(), GB18030.name().to_string()));
    }
    let (win_str, _, _) = WINDOWS_1252.decode(payload);
    Ok((win_str.into_owned(), WINDOWS_1252.name().to_string()))
}

/// Two-pass fault-tolerant BibTeX parser preserving source order, line spans, broken blocks,
/// `@string` macro expansion, `#` concatenation, and filtered `crossref` inheritance.
pub fn parse_bibtex_bytes(bytes: &[u8], requested_encoding: Option<&str>) -> Result<IngestOutput> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let sha256 = hex::encode(hasher.finalize());

    let (text, encoding) = decode_bib_bytes(bytes, requested_encoding)?;
    let line_starts = compute_line_starts(&text);

    let raw_blocks = scan_top_level_blocks(&text, &line_starts);

    let mut string_macros: BTreeMap<String, String> = default_month_macros();
    let mut directives = Vec::new();
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    let mut scanned_blocks = 0usize;
    let mut directive_count = 0usize;
    let mut unparsed_segment_count = 0usize;

    for blk in raw_blocks {
        match blk {
            RawBlock::CommentLine => {
                // Pure `%` comments outside @blocks are ignored silently
            }
            RawBlock::UnparsedGap {
                start_line,
                end_line,
                raw,
            } => {
                // Check if this stray text contains meaningful broken BibTeX content
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                scanned_blocks += 1;
                // If it looks like a broken entry missing `@` (e.g., `article{key, title=...}`), keep as broken entry!
                if trimmed.contains('=') && (trimmed.contains('{') || trimmed.contains('}')) {
                    let ordinal = entries.len() + 1;
                    entries.push(ParsedBibEntry {
                        ordinal,
                        bibkey: format!("__corrupt_line_{}", start_line),
                        raw_entry_type: "corrupt".to_string(),
                        start_line,
                        end_line,
                        raw_bibtex: raw,
                        parse_ok: false,
                        parse_errors: vec![format!(
                            "Corrupted block missing '@' header at lines {}-{}",
                            start_line, end_line
                        )],
                        raw_fields: BTreeMap::new(),
                    });
                } else {
                    unparsed_segment_count += 1;
                    warnings.push(format!(
                        "Unparsed non-comment segment at lines {}-{}: {}",
                        start_line,
                        end_line,
                        truncate_preview(trimmed, 80)
                    ));
                    directives.push(DirectiveBlock {
                        kind: "unparsed_segment".to_string(),
                        start_line,
                        end_line,
                        key: None,
                        raw_text: raw,
                    });
                }
            }
            RawBlock::AtBlock {
                entry_type,
                start_line,
                end_line,
                raw,
                body,
                unclosed,
            } => {
                scanned_blocks += 1;
                let lower_type = entry_type.to_ascii_lowercase();
                if lower_type == "comment" || lower_type == "preamble" {
                    directive_count += 1;
                    directives.push(DirectiveBlock {
                        kind: format!("@{}", lower_type),
                        start_line,
                        end_line,
                        key: None,
                        raw_text: raw,
                    });
                    continue;
                }
                if lower_type == "string" {
                    directive_count += 1;
                    let mut key_opt = None;
                    if !unclosed {
                        if let Some((k, v)) = parse_string_directive(&body, &string_macros) {
                            key_opt = Some(k.clone());
                            string_macros.insert(k.to_ascii_lowercase(), v);
                        } else {
                            warnings.push(format!(
                                "Malformed @string directive at lines {}-{}",
                                start_line, end_line
                            ));
                        }
                    } else {
                        warnings.push(format!(
                            "Unclosed @string directive at lines {}-{}",
                            start_line, end_line
                        ));
                    }
                    directives.push(DirectiveBlock {
                        kind: "@string".to_string(),
                        start_line,
                        end_line,
                        key: key_opt,
                        raw_text: raw,
                    });
                    continue;
                }

                // Literature / resource entry! Counts toward denominator N.
                let ordinal = entries.len() + 1;
                let parsed = parse_single_entry(
                    ordinal,
                    &lower_type,
                    start_line,
                    end_line,
                    &raw,
                    &body,
                    unclosed,
                    &string_macros,
                );
                entries.push(parsed);
            }
        }
    }

    // Pass 2b: Resolve `crossref` inheritance across parsed entries without inheriting volume-level DOI!
    resolve_crossref_inheritance(&mut entries, &mut warnings);

    Ok(IngestOutput {
        sha256,
        encoding,
        scanned_blocks,
        directive_count,
        unparsed_segment_count,
        directives,
        entries,
        warnings,
    })
}

fn default_month_macros() -> BTreeMap<String, String> {
    let pairs = [
        ("jan", "January"),
        ("feb", "February"),
        ("mar", "March"),
        ("apr", "April"),
        ("may", "May"),
        ("jun", "June"),
        ("jul", "July"),
        ("aug", "August"),
        ("sep", "September"),
        ("oct", "October"),
        ("nov", "November"),
        ("dec", "December"),
    ];
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn offset_to_line(line_starts: &[usize], offset: usize) -> usize {
    match line_starts.binary_search(&offset) {
        Ok(idx) => idx + 1,
        Err(idx) => idx,
    }
}

enum RawBlock {
    CommentLine,
    UnparsedGap {
        start_line: usize,
        end_line: usize,
        raw: String,
    },
    AtBlock {
        entry_type: String,
        start_line: usize,
        end_line: usize,
        raw: String,
        body: String,
        unclosed: bool,
    },
}

fn advance_past_escape(text: &str, backslash_pos: usize) -> usize {
    let after = backslash_pos + 1;
    if after >= text.len() {
        return text.len();
    }
    let next_len = text[after..]
        .chars()
        .next()
        .map(|ch| ch.len_utf8())
        .unwrap_or(1);
    after + next_len
}

fn scan_top_level_blocks(text: &str, line_starts: &[usize]) -> Vec<RawBlock> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut blocks = Vec::new();

    while pos < len {
        // Skip whitespace
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            break;
        }

        // `%` line comment outside @entry
        if bytes[pos] == b'%' {
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            blocks.push(RawBlock::CommentLine);
            continue;
        }

        if bytes[pos] == b'@' {
            let block_start = pos;
            pos += 1;
            while pos < len && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let type_start = pos;
            while pos < len && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_' || bytes[pos] == b'-') {
                pos += 1;
            }
            let entry_type = text[type_start..pos].trim().to_string();
            while pos < len && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }

            if entry_type.is_empty() || pos >= len || (bytes[pos] != b'{' && bytes[pos] != b'(') {
                // Broken @ header: consume until next top-level `\n@` or EOF
                let mut end = pos;
                while end < len {
                    if bytes[end] == b'\n' && end + 1 < len && bytes[end + 1] == b'@' {
                        break;
                    }
                    end += 1;
                }
                let start_line = offset_to_line(line_starts, block_start);
                let end_line = offset_to_line(line_starts, end.saturating_sub(1).max(block_start));
                blocks.push(RawBlock::AtBlock {
                    entry_type: if entry_type.is_empty() {
                        "unknown".to_string()
                    } else {
                        entry_type
                    },
                    start_line,
                    end_line,
                    raw: text[block_start..end].to_string(),
                    body: String::new(),
                    unclosed: true,
                });
                pos = end;
                continue;
            }

            let open_delim = bytes[pos];
            let close_delim = if open_delim == b'{' { b'}' } else { b')' };
            let body_start = pos + 1;
            pos += 1;

            let mut brace_depth = 1i32;
            let mut in_quotes = false;
            let mut closed_at = None;
            let mut recovered_next_at = None;

            while pos < len {
                let c = bytes[pos];
                if c == b'\\' {
                    pos = advance_past_escape(text, pos);
                    continue;
                }
                if c == b'"' && open_delim == b'{' && brace_depth == 1 {
                    in_quotes = !in_quotes;
                    pos += 1;
                    continue;
                }
                if !in_quotes {
                    // Fault recovery: if an entry forgot its closing `}` and a brand-new `@article{` starts at column 0
                    if c == b'@'
                        && pos > body_start
                        && bytes[pos - 1] == b'\n'
                        && looks_like_new_entry_header(&text[pos..])
                    {
                        recovered_next_at = Some(pos);
                        break;
                    }
                    if c == open_delim || (open_delim == b'(' && c == b'{') {
                        brace_depth += 1;
                    } else if c == close_delim || (open_delim == b'(' && c == b'}') {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            closed_at = Some(pos);
                            pos += 1;
                            break;
                        }
                    }
                }
                pos += 1;
            }

            if let Some(close_idx) = closed_at {
                let start_line = offset_to_line(line_starts, block_start);
                let end_line = offset_to_line(line_starts, close_idx);
                blocks.push(RawBlock::AtBlock {
                    entry_type,
                    start_line,
                    end_line,
                    raw: text[block_start..=close_idx].to_string(),
                    body: text[body_start..close_idx].to_string(),
                    unclosed: false,
                });
            } else {
                let stop = recovered_next_at.unwrap_or(len);
                let start_line = offset_to_line(line_starts, block_start);
                let end_line = offset_to_line(line_starts, stop.saturating_sub(1).max(block_start));
                blocks.push(RawBlock::AtBlock {
                    entry_type,
                    start_line,
                    end_line,
                    raw: text[block_start..stop].trim_end().to_string(),
                    body: text[body_start..stop].to_string(),
                    unclosed: true,
                });
                pos = stop;
            }
        } else {
            // Non-@ text outside blocks
            let gap_start = pos;
            while pos < len {
                if bytes[pos] == b'@' && (pos == gap_start || bytes[pos - 1].is_ascii_whitespace()) {
                    break;
                }
                if bytes[pos] == b'%' && (pos == gap_start || bytes[pos - 1] == b'\n') {
                    break;
                }
                pos += 1;
            }
            let raw_gap = text[gap_start..pos].to_string();
            if !raw_gap.trim().is_empty() {
                let start_line = offset_to_line(line_starts, gap_start);
                let end_line = offset_to_line(line_starts, pos.saturating_sub(1).max(gap_start));
                blocks.push(RawBlock::UnparsedGap {
                    start_line,
                    end_line,
                    raw: raw_gap,
                });
            }
        }
    }

    blocks
}

fn looks_like_new_entry_header(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    if bytes.first() != Some(&b'@') {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if i <= 2 {
        return false;
    }
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i < bytes.len() && (bytes[i] == b'{' || bytes[i] == b'(')
}

fn parse_string_directive(
    body: &str,
    macros: &BTreeMap<String, String>,
) -> Option<(String, String)> {
    let eq_pos = body.find('=')?;
    let name = body[..eq_pos].trim().to_string();
    if name.is_empty() {
        return None;
    }
    let rhs = body[eq_pos + 1..].trim().trim_end_matches(',').trim();
    let mut errors = Vec::new();
    let val = evaluate_field_expr(rhs, macros, &mut errors);
    Some((name, val))
}

fn parse_single_entry(
    ordinal: usize,
    entry_type: &str,
    start_line: usize,
    end_line: usize,
    raw: &str,
    body: &str,
    unclosed: bool,
    macros: &BTreeMap<String, String>,
) -> ParsedBibEntry {
    let mut parse_errors = Vec::new();
    if unclosed {
        parse_errors.push(format!(
            "Unclosed braces in @{} starting at line {}",
            entry_type, start_line
        ));
    }

    // Extract BibKey up to first top-level comma
    let first_comma = find_top_level_comma(body);
    let (bibkey_raw, fields_slice) = match first_comma {
        Some(idx) => (body[..idx].trim(), &body[idx + 1..]),
        None => (body.trim(), ""),
    };

    let mut bibkey = bibkey_raw.to_string();
    let mut fatal_error = unclosed;

    if bibkey.is_empty() || bibkey.contains('=') || bibkey.contains('\n') {
        parse_errors.push(format!(
            "Missing or invalid BibKey in @{} at line {}",
            entry_type, start_line
        ));
        if bibkey.is_empty() || bibkey.contains('=') {
            bibkey = format!("__missing_key_{}", ordinal);
            fatal_error = true;
        }
    }

    let mut raw_fields = BTreeMap::new();
    let segments = split_top_level_commas(fields_slice);
    for seg in segments {
        let s = seg.trim();
        if s.is_empty() || s.starts_with('%') {
            continue;
        }
        // Strip leading comment lines inside segment
        let cleaned = strip_leading_comment_lines(s);
        if cleaned.is_empty() {
            continue;
        }
        let Some(eq_idx) = find_top_level_equals(cleaned) else {
            parse_errors.push(format!(
                "Malformed field assignment '{}' at lines {}-{}",
                truncate_preview(cleaned, 48),
                start_line,
                end_line
            ));
            fatal_error = true;
            continue;
        };
        let field_name = cleaned[..eq_idx].trim().to_ascii_lowercase();
        let rhs = cleaned[eq_idx + 1..].trim();
        if field_name.is_empty() || !is_valid_field_ident(&field_name) {
            parse_errors.push(format!("Invalid field identifier '{}'", field_name));
            fatal_error = true;
            continue;
        }
        if rhs.is_empty() {
            parse_errors.push(format!("Empty expression for field '{}'", field_name));
            fatal_error = true;
            continue;
        }

        let val = evaluate_field_expr(rhs, macros, &mut parse_errors);
        if raw_fields.contains_key(&field_name) {
            parse_errors.push(format!(
                "Duplicate field '{}' in entry '{}'; keeping first occurrence",
                field_name, bibkey
            ));
        } else {
            raw_fields.insert(field_name, val);
        }
    }

    if raw_fields.is_empty() {
        parse_errors.push(format!(
            "Entry '{}' has no recoverable fields",
            bibkey
        ));
        fatal_error = true;
    }

    ParsedBibEntry {
        ordinal,
        bibkey,
        raw_entry_type: entry_type.to_string(),
        start_line,
        end_line,
        raw_bibtex: raw.to_string(),
        parse_ok: !fatal_error,
        parse_errors,
        raw_fields,
    }
}

fn strip_leading_comment_lines(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if trimmed.starts_with('%') {
            if let Some(nl) = trimmed.find('\n') {
                s = &trimmed[nl + 1..];
            } else {
                return "";
            }
        } else {
            return trimmed;
        }
    }
}

fn is_valid_field_ident(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
}

fn find_top_level_comma(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_quotes = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            i = advance_past_escape(s, i);
            continue;
        }
        if c == b'"' && depth == 0 {
            in_quotes = !in_quotes;
        } else if !in_quotes {
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth = (depth - 1).max(0);
            } else if c == b',' && depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_top_level_equals(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_quotes = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            i = advance_past_escape(s, i);
            continue;
        }
        if c == b'"' && depth == 0 {
            in_quotes = !in_quotes;
        } else if !in_quotes {
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth = (depth - 1).max(0);
            } else if c == b'=' && depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut in_quotes = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            i = advance_past_escape(s, i);
            continue;
        }
        if c == b'"' && depth == 0 {
            in_quotes = !in_quotes;
        } else if !in_quotes {
            if c == b'%' {
                // Skip comment until end of line
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth = (depth - 1).max(0);
            } else if c == b',' && depth == 0 {
                parts.push(&s[start..i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start < bytes.len() {
        parts.push(&s[start..]);
    }
    parts
}

/// Evaluates BibTeX `#` string concatenation, braced literals `{...}`, quoted literals `"..."`,
/// bare numbers, and `@string` macro references. Records unresolved macros explicitly.
fn evaluate_field_expr(
    rhs: &str,
    macros: &BTreeMap<String, String>,
    errors: &mut Vec<String>,
) -> String {
    let tokens = split_concat_tokens(rhs);
    let mut out = String::new();

    for tok in tokens {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('{') && t.ends_with('}') && t.len() >= 2 && is_single_outer_brace(t) {
            out.push_str(&t[1..t.len() - 1]);
        } else if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
            let inner = &t[1..t.len() - 1];
            out.push_str(&inner.replace("\\\"", "\""));
        } else if t.chars().all(|c| c.is_ascii_digit()) {
            out.push_str(t);
        } else {
            let key = t.to_ascii_lowercase();
            if let Some(expanded) = macros.get(&key) {
                out.push_str(expanded);
            } else {
                errors.push(format!("Unresolved @string macro '{}'", t));
                out.push_str(t);
            }
        }
    }
    out
}

fn is_single_outer_brace(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            i = advance_past_escape(s, i);
            continue;
        }
        if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth -= 1;
            if depth == 0 && i + 1 < bytes.len() {
                return false;
            }
        }
        i += 1;
    }
    depth == 0
}

fn split_concat_tokens(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut in_quotes = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            i = advance_past_escape(s, i);
            continue;
        }
        if c == b'"' && depth == 0 {
            in_quotes = !in_quotes;
        } else if !in_quotes {
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth = (depth - 1).max(0);
            } else if c == b'#' && depth == 0 {
                parts.push(&s[start..i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start <= bytes.len() {
        parts.push(&s[start..]);
    }
    parts
}

/// Applies `crossref` inheritance safely (Section 3.2):
/// - Detects circular references (`A -> B -> A`).
/// - Inherits ONLY applicable container fields (`booktitle`, `year`, `publisher`, `editor`, `series`, `volume`, `number`, `month`, `address`).
/// - NEVER inherits volume-level `doi`, `url`, `eprint`, `pages`, or `title` as the child paper's own `doi`/`title`!
///   (If parent is `@proceedings` and has `title` while child lacks `booktitle`, maps parent `title` -> child `booktitle`).
fn resolve_crossref_inheritance(entries: &mut [ParsedBibEntry], warnings: &mut Vec<String>) {
    let mut key_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, e) in entries.iter().enumerate() {
        // First occurrence wins for crossref lookup
        key_to_idx
            .entry(e.bibkey.to_ascii_lowercase())
            .or_insert(idx);
    }

    const INHERITABLE_CONTAINER_FIELDS: &[&str] = &[
        "booktitle",
        "year",
        "publisher",
        "editor",
        "series",
        "volume",
        "number",
        "month",
        "address",
        "organization",
    ];

    for idx in 0..entries.len() {
        let Some(first_target) = entries[idx]
            .raw_fields
            .get("crossref")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let mut visited = BTreeSet::new();
        visited.insert(entries[idx].bibkey.to_ascii_lowercase());
        let mut current_target = first_target;

        while let Some(&parent_idx) = key_to_idx.get(&current_target) {
            if !visited.insert(current_target.clone()) {
                let msg = format!(
                    "Circular crossref detected involving '{}'",
                    entries[idx].bibkey
                );
                entries[idx].parse_errors.push(msg.clone());
                warnings.push(msg);
                break;
            }

            let parent_type = entries[parent_idx].raw_entry_type.clone();
            let parent_fields = entries[parent_idx].raw_fields.clone();

            for &f in INHERITABLE_CONTAINER_FIELDS {
                if !entries[idx].raw_fields.contains_key(f) {
                    if let Some(pval) = parent_fields.get(f) {
                        entries[idx].raw_fields.insert(f.to_string(), pval.clone());
                    }
                }
            }
            // If parent is `@proceedings` or `@book` with `title` and child needs `booktitle`:
            if !entries[idx].raw_fields.contains_key("booktitle")
                && matches!(parent_type.as_str(), "proceedings" | "book" | "collection")
            {
                if let Some(ptitle) = parent_fields.get("title") {
                    entries[idx]
                        .raw_fields
                        .insert("booktitle".to_string(), ptitle.clone());
                }
            }
            // Explicitly NEVER inherit parent `doi` into child `doi` (record as `volume_doi` metadata only if desired)
            if let Some(pdoi) = parent_fields.get("doi") {
                entries[idx]
                    .raw_fields
                    .entry("_inherited_volume_doi".to_string())
                    .or_insert_with(|| pdoi.clone());
            }

            match parent_fields
                .get("crossref")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                Some(next_t) => {
                    if visited.contains(&next_t) {
                        let msg = format!(
                            "Circular crossref detected involving '{}'",
                            entries[idx].bibkey
                        );
                        entries[idx].parse_errors.push(msg.clone());
                        warnings.push(msg);
                        break;
                    }
                    current_target = next_t;
                }
                None => break,
            }
        }
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let prefix: String = clean.chars().take(max_chars).collect();
        format!("{}…", prefix)
    }
}
