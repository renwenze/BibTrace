use crate::ingest::ParsedBibEntry;
use crate::models::{
    AuthorName, DuplicateGroupKind, DuplicateGroupView, DuplicateMemberView, ExtractedIds,
    ResourceCategory, ReviewState,
};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

static DOI_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(10\.\d{4,9}/[-._;()/:A-Z0-9]+)").unwrap()
});

static ARXIV_NEW_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:arxiv[:./\s]+|10\.48550/arxiv\.|arxiv\.org/(?:abs|pdf)/)?\b(\d{4}\.\d{4,5})(v\d+)?\b").unwrap()
});

static ARXIV_OLD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:arxiv[:./\s]+|arxiv\.org/(?:abs|pdf)/)([a-z\-]+(?:\.[a-z]{2})?/\d{7})(v\d+)?\b").unwrap()
});

static ACL_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:aclanthology\.org/|10\.18653/v1/)([A-Z]\d{2}-\d{4}|20\d{2}\.[a-z0-9\-]+\.\d+)").unwrap()
});

static OPENREVIEW_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"openreview\.net/(?:forum|pdf)\?id=([A-Za-z0-9_\-]+)").unwrap()
});

static DBLP_REC_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"dblp\.org/rec/([a-z0-9/_-]+?)(?:\.html|\.bib|\.xml)?(?:$|[?#\s])").unwrap()
});

static URL_EXTRACT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"https?://[^\s{}<>]+").unwrap()
});

#[derive(Debug, Clone)]
pub struct NormalizedEntryData {
    pub normalized_fields: BTreeMap<String, String>,
    pub authors: Vec<AuthorName>,
    pub editors: Vec<AuthorName>,
    pub extracted_ids: ExtractedIds,
    pub resource_category: ResourceCategory,
}

pub fn normalize_parsed_entry(entry: &ParsedBibEntry) -> NormalizedEntryData {
    let mut normalized_fields = BTreeMap::new();
    for (k, v) in &entry.raw_fields {
        if k.starts_with('_') {
            continue;
        }
        let norm = match k.as_str() {
            "pages" => normalize_pages(v),
            "doi" => normalize_doi_str(v).unwrap_or_else(|| collapse_ws(&strip_latex(v))),
            "year" => extract_four_digit_year(v).unwrap_or_else(|| collapse_ws(&strip_latex(v))),
            _ => collapse_ws(&strip_latex(v)),
        };
        normalized_fields.insert(k.clone(), norm);
    }

    // Support modern `biblatex` standard field aliases (`journaltitle` -> `journal`, `date` -> `year`, `issue` -> `number`)
    if !normalized_fields.contains_key("journal") {
        if let Some(jt) = normalized_fields.get("journaltitle").cloned() {
            if !jt.is_empty() {
                normalized_fields.insert("journal".to_string(), jt);
            }
        }
    }
    if !normalized_fields.contains_key("year") {
        if let Some(dt) = entry.raw_fields.get("date") {
            if let Some(y4) = extract_four_digit_year(dt) {
                normalized_fields.insert("year".to_string(), y4);
            }
        }
    }
    if !normalized_fields.contains_key("number") {
        if let Some(iss) = normalized_fields.get("issue").cloned() {
            if !iss.is_empty() {
                normalized_fields.insert("number".to_string(), iss);
            }
        }
    }
    normalized_fields.insert(
        "_entry_type".to_string(),
        entry.raw_entry_type.to_ascii_lowercase(),
    );

    let authors = entry
        .raw_fields
        .get("author")
        .map(|a| parse_bibtex_authors(a))
        .unwrap_or_default();

    let editors = entry
        .raw_fields
        .get("editor")
        .map(|e| parse_bibtex_authors(e))
        .unwrap_or_default();

    let extracted_ids = extract_identifiers(&entry.raw_fields);
    let resource_category = classify_resource(&entry.raw_entry_type, &normalized_fields, &extracted_ids);

    NormalizedEntryData {
        normalized_fields,
        authors,
        editors,
        extracted_ids,
        resource_category,
    }
}

/// Decodes XML/HTML entities frequently returned in Crossref / OpenAlex / Europe PMC JSON
/// (e.g. `Neuroscience &amp; Biobehavioral Reviews` -> `Neuroscience & Biobehavioral Reviews`).
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut s = input
        .replace("&amp;", "&")
        .replace("&AMP;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&rsquo;", "'")
        .replace("&lsquo;", "'")
        .replace("&ldquo;", "\"")
        .replace("&rdquo;", "\"")
        .replace("&ndash;", "–")
        .replace("&#8211;", "–")
        .replace("&#x2013;", "–")
        .replace("&mdash;", "—")
        .replace("&#8212;", "—")
        .replace("&#x2014;", "—")
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">");

    static DEC_ENT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"&#(\d{2,5});").unwrap());
    static HEX_ENT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)&#x([0-9a-f]{2,5});").unwrap());

    if s.contains("&#") {
        s = DEC_ENT_RE
            .replace_all(&s, |caps: &regex::Captures| {
                caps[1]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string())
                    .unwrap_or_default()
            })
            .into_owned();
        s = HEX_ENT_RE
            .replace_all(&s, |caps: &regex::Captures| {
                u32::from_str_radix(&caps[1], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string())
                    .unwrap_or_default()
            })
            .into_owned();
    }
    s
}

/// Strips benign inline publisher JATS/HTML formatting tags returned by Crossref/OpenAlex/Europe PMC
/// (such as `<i>`, `</i>`, `<b>`, `<em>`, `<scp>`, `<sub>`, `<sup>`) and decodes HTML entities.
pub fn strip_publisher_inline_tags(input: &str) -> String {
    static INLINE_FMT_TAG_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)</?(?:i|b|em|strong|scp|sub|sup|u|small|span|p|mml:[a-z0-9_]+)(?:\s+[^>]*)?>")
            .unwrap()
    });
    let replaced = INLINE_FMT_TAG_RE.replace_all(input, " ");
    collapse_ws(&decode_html_entities(&replaced))
}

/// Canonicalizes official journal / venue names returned by bibliographic indexes (PubMed/MEDLINE,
/// Europe PMC, ISSN registries, OpenAlex, Crossref) by stripping non-title geographic/city/edition
/// catalog suffixes (e.g. `Science (New York, N.Y.)` -> `Science`, `The Lancet (London, England)` -> `The Lancet`,
/// `Proceedings of the National Academy of Sciences of the United States of America` ->
/// `Proceedings of the National Academy of Sciences`).
pub fn sanitize_canonical_venue_name(input: &str) -> String {
    static MEDLINE_PAREN_QUALIFIER_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(
            r"(?i)\s*\((?:[a-z][a-z.\-\s]+,\s*[a-z][a-z.\-\s]+|london|new york|chicago|boston|baltimore|philadelphia|washington|cambridge|oxford|amsterdam|basel|berlin|heidelberg|stuttgart|paris|tokyo|beijing|shanghai|clinical research ed\.?|british edition|international edition|online|print|electronic|\d{4}(?:\s*[-–]\s*\d{0,4})?)\)\s*$",
        )
        .unwrap()
    });
    static OFFICIAL_SUBTITLE_NOISE_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\s*:\s*(?:an?\s+)?official\s+(?:journal|publication)\s+of\s+.+$").unwrap()
    });
    static PNAS_USA_SUFFIX_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(
            r"(?i)^proceedings\s+of\s+the\s+national\s+academy\s+of\s+sciences\s+of\s+the\s+united\s+states\s+of\s+america\.?$",
        )
        .unwrap()
    });
    static JAMA_SUBTITLE_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)^jama\s*:\s*the\s+journal\s+of\s+the\s+american\s+medical\s+association\.?$")
            .unwrap()
    });

    let mut clean = strip_publisher_inline_tags(input);
    loop {
        let next = MEDLINE_PAREN_QUALIFIER_RE.replace(&clean, "").trim().to_string();
        if next == clean {
            break;
        }
        clean = next;
    }
    clean = OFFICIAL_SUBTITLE_NOISE_RE
        .replace(&clean, "")
        .trim()
        .trim_end_matches('.')
        .trim()
        .to_string();

    if PNAS_USA_SUFFIX_RE.is_match(&clean) {
        return "Proceedings of the National Academy of Sciences".to_string();
    }
    if JAMA_SUBTITLE_RE.is_match(&clean) {
        return "JAMA".to_string();
    }
    collapse_ws(&clean)
}

/// Sanitizes a free-text scholarly query string before passing to OpenAlex, Europe PMC, Crossref, DBLP,
/// or arXiv search endpoints so reserved punctuation (`:`, `/`, `--`, parentheses, LaTeX math symbols)
/// and uppercase boolean keywords (`AND`, `OR`, `NOT`) never trigger 0-hit query parser failures.
pub fn sanitize_scholarly_search_query(raw: &str) -> String {
    let stripped = strip_latex(&strip_publisher_inline_tags(raw));
    let mut buf = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        if ch.is_alphanumeric() || ch == '\'' || ch == '’' {
            buf.push(ch);
        } else {
            buf.push(' ');
        }
    }
    buf.split_whitespace()
        .map(|tok| match tok {
            "AND" => "and",
            "OR" => "or",
            "NOT" => "not",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn apply_latex_accent(cmd: &str, base: char) -> Option<char> {
    let b = match base {
        'ı' => 'i',
        'ȷ' => 'j',
        other => other,
    };
    match (cmd, b) {
        ("'", 'a') => Some('á'), ("'", 'A') => Some('Á'),
        ("'", 'e') => Some('é'), ("'", 'E') => Some('É'),
        ("'", 'i') => Some('í'), ("'", 'I') => Some('Í'),
        ("'", 'o') => Some('ó'), ("'", 'O') => Some('Ó'),
        ("'", 'u') => Some('ú'), ("'", 'U') => Some('Ú'),
        ("'", 'y') => Some('ý'), ("'", 'Y') => Some('Ý'),
        ("'", 'c') => Some('ć'), ("'", 'C') => Some('Ć'),
        ("'", 'n') => Some('ń'), ("'", 'N') => Some('Ń'),
        ("'", 's') => Some('ś'), ("'", 'S') => Some('Ś'),
        ("'", 'z') => Some('ź'), ("'", 'Z') => Some('Ź'),
        ("'", 'l') => Some('ĺ'), ("'", 'L') => Some('Ĺ'),
        ("'", 'r') => Some('ŕ'), ("'", 'R') => Some('Ŕ'),
        ("`", 'a') => Some('à'), ("`", 'A') => Some('À'),
        ("`", 'e') => Some('è'), ("`", 'E') => Some('È'),
        ("`", 'i') => Some('ì'), ("`", 'I') => Some('Ì'),
        ("`", 'o') => Some('ò'), ("`", 'O') => Some('Ò'),
        ("`", 'u') => Some('ù'), ("`", 'U') => Some('Ù'),
        ("\"", 'a') => Some('ä'), ("\"", 'A') => Some('Ä'),
        ("\"", 'e') => Some('ë'), ("\"", 'E') => Some('Ë'),
        ("\"", 'i') => Some('ï'), ("\"", 'I') => Some('Ï'),
        ("\"", 'o') => Some('ö'), ("\"", 'O') => Some('Ö'),
        ("\"", 'u') => Some('ü'), ("\"", 'U') => Some('Ü'),
        ("\"", 'y') => Some('ÿ'), ("\"", 'Y') => Some('Ÿ'),
        ("^", 'a') => Some('â'), ("^", 'A') => Some('Â'),
        ("^", 'e') => Some('ê'), ("^", 'E') => Some('Ê'),
        ("^", 'i') => Some('î'), ("^", 'I') => Some('Î'),
        ("^", 'o') => Some('ô'), ("^", 'O') => Some('Ô'),
        ("^", 'u') => Some('û'), ("^", 'U') => Some('Û'),
        ("^", 'c') => Some('ĉ'), ("^", 'g') => Some('ĝ'),
        ("^", 's') => Some('ŝ'), ("^", 'w') => Some('ŵ'), ("^", 'y') => Some('ŷ'),
        ("~", 'a') => Some('ã'), ("~", 'A') => Some('Ã'),
        ("~", 'n') => Some('ñ'), ("~", 'N') => Some('Ñ'),
        ("~", 'o') => Some('õ'), ("~", 'O') => Some('Õ'),
        ("~", 'i') => Some('ĩ'), ("~", 'u') => Some('ũ'),
        ("=", 'a') => Some('ā'), ("=", 'A') => Some('Ā'),
        ("=", 'e') => Some('ē'), ("=", 'E') => Some('Ē'),
        ("=", 'i') => Some('ī'), ("=", 'I') => Some('Ī'),
        ("=", 'o') => Some('ō'), ("=", 'O') => Some('Ō'),
        ("=", 'u') => Some('ū'), ("=", 'U') => Some('Ū'),
        (".", 'z') => Some('ż'), (".", 'Z') => Some('Ż'),
        (".", 'e') => Some('ė'), (".", 'E') => Some('Ė'),
        (".", 'c') => Some('ċ'), (".", 'g') => Some('ġ'),
        (".", 'I') => Some('İ'), (".", 'i') => Some('i'),
        ("v", 'c') => Some('č'), ("v", 'C') => Some('Č'),
        ("v", 's') => Some('š'), ("v", 'S') => Some('Š'),
        ("v", 'z') => Some('ž'), ("v", 'Z') => Some('Ž'),
        ("v", 'r') => Some('ř'), ("v", 'R') => Some('Ř'),
        ("v", 'e') => Some('ě'), ("v", 'E') => Some('Ě'),
        ("v", 'd') => Some('ď'), ("v", 'D') => Some('Ď'),
        ("v", 't') => Some('ť'), ("v", 'T') => Some('Ť'),
        ("v", 'n') => Some('ň'), ("v", 'N') => Some('Ň'),
        ("v", 'a') => Some('ǎ'), ("v", 'i') => Some('ǐ'),
        ("v", 'o') => Some('ǒ'), ("v", 'u') => Some('ǔ'),
        ("u", 'a') => Some('ă'), ("u", 'A') => Some('Ă'),
        ("u", 'g') => Some('ğ'), ("u", 'G') => Some('Ğ'),
        ("u", 'u') => Some('ŭ'), ("u", 'i') => Some('ĭ'),
        ("H", 'o') => Some('ő'), ("H", 'O') => Some('Ő'),
        ("H", 'u') => Some('ű'), ("H", 'U') => Some('Ű'),
        ("c", 'c') => Some('ç'), ("c", 'C') => Some('Ç'),
        ("c", 's') => Some('ş'), ("c", 'S') => Some('Ş'),
        ("c", 't') => Some('ţ'), ("c", 'T') => Some('Ţ'),
        ("c", 'k') => Some('ķ'), ("c", 'l') => Some('ļ'), ("c", 'n') => Some('ņ'),
        ("k", 'a') => Some('ą'), ("k", 'A') => Some('Ą'),
        ("k", 'e') => Some('ę'), ("k", 'E') => Some('Ę'),
        ("r", 'a') => Some('å'), ("r", 'A') => Some('Å'),
        ("r", 'u') => Some('ů'), ("r", 'U') => Some('Ů'),
        // Fallback: strip accent cleanly to base ASCII letter so unknown rare combos never leave raw `\cmd`!
        _ if b.is_ascii_alphabetic() => Some(b),
        _ => None,
    }
}

/// Converts ALL LaTeX accent syntax variants (including `{\'\i}`, `\'\i`, `\'{\i}`, `{\'i}`, `\'{i}`,
/// `{\~{n}}`, `\v{z}`, `\l`, `\o`, `\ss`, `\aa`, inline math Greek/subscripts) and HTML entities
/// to clean Unicode while strictly preserving numbers, decimals, signs, and version tags.
pub fn strip_latex(input: &str) -> String {
    static LATEX_SYMBOL_ACCENT_RE: Lazy<Regex> = Lazy::new(|| {
        // Matches `\'`, `` \` ``, `\"`, `\^`, `\~`, `\=`, `\.` followed by `{\i}`, `\i`, `{a}`, or `a`
        Regex::new(r#"\\(['`"\^~=\.])\s*(?:\{\\([ijIJ])\}|\\([ijIJ])|\{\s*([A-Za-z])\s*\}|([A-Za-z]))"#)
            .unwrap()
    });
    static LATEX_LETTER_ACCENT_RE: Lazy<Regex> = Lazy::new(|| {
        // Matches `\v{z}`, `{\v z}`, `\c{c}`, `\H{o}`, `\u{g}`, `\k{a}`, `\r{a}`, `\d{a}`, `\b{o}`
        Regex::new(r#"\\([vVuHcCkrdDb])\s*(?:\{\\([ijIJ])\}|\{\s*([A-Za-z])\s*\}|\s+\\([ijIJ])|\s+([A-Za-z]))"#)
            .unwrap()
    });
    static LATEX_SPECIAL_CMD_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r#"\\(aa|AA|ae|AE|oe|OE|ss|SS|dj|DJ|dh|DH|th|TH|l|L|o|O|i|j)(?:\{\}|\b|\s)"#)
            .unwrap()
    });
    static INLINE_GREEK_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r#"\\(alpha|beta|gamma|delta|epsilon|theta|lambda|mu|pi|sigma|tau|phi|omega|Alpha|Beta|Gamma|Delta|Lambda|Omega)\b"#)
            .unwrap()
    });

    let mut s = decode_html_entities(input);

    // 1. General symbol accents (`\'`, `` \` ``, `\"`, `\^`, `\~`, `\=`, `\.`)
    if s.contains('\\') {
        s = LATEX_SYMBOL_ACCENT_RE
            .replace_all(&s, |caps: &regex::Captures| {
                let cmd = &caps[1];
                let base_str = caps
                    .get(2)
                    .or_else(|| caps.get(3))
                    .or_else(|| caps.get(4))
                    .or_else(|| caps.get(5))
                    .map(|m| m.as_str())
                    .unwrap_or("a");
                let ch = base_str.chars().next().unwrap_or('a');
                apply_latex_accent(cmd, ch)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| base_str.to_string())
            })
            .into_owned();

        // 2. General letter accents (`\v`, `\u`, `\H`, `\c`, `\k`, `\r`, `\d`, `\b`)
        s = LATEX_LETTER_ACCENT_RE
            .replace_all(&s, |caps: &regex::Captures| {
                let cmd = &caps[1];
                let base_str = caps
                    .get(2)
                    .or_else(|| caps.get(3))
                    .or_else(|| caps.get(4))
                    .or_else(|| caps.get(5))
                    .map(|m| m.as_str())
                    .unwrap_or("a");
                let ch = base_str.chars().next().unwrap_or('a');
                apply_latex_accent(cmd, ch)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| base_str.to_string())
            })
            .into_owned();

        // 3. Standalone special European letters (`{\l}`, `\l{}`, `\o`, `\ss`, `\aa`, `\ae`, `\oe`, `\i`)
        s = LATEX_SPECIAL_CMD_RE
            .replace_all(&s, |caps: &regex::Captures| match &caps[1] {
                "l" => "ł",
                "L" => "Ł",
                "o" => "ø",
                "O" => "Ø",
                "aa" => "å",
                "AA" => "Å",
                "ae" => "æ",
                "AE" => "Æ",
                "oe" => "œ",
                "OE" => "Œ",
                "ss" => "ß",
                "SS" => "SS",
                "dj" => "đ",
                "DJ" => "Đ",
                "dh" => "ð",
                "DH" => "Ð",
                "th" => "þ",
                "TH" => "Þ",
                "i" => "i",
                "j" => "j",
                _ => "",
            })
            .into_owned();

        // Handle `{\l}` / `{\o}` / `{\i}` directly preceding `}` where `\b` before `}` applies
        for &(pat, rep) in &[
            (r"{\l}", "ł"),
            (r"{\L}", "Ł"),
            (r"{\o}", "ø"),
            (r"{\O}", "Ø"),
            (r"{\i}", "i"),
            (r"{\j}", "j"),
            (r"{\ss}", "ß"),
            (r"{\aa}", "å"),
            (r"{\AA}", "Å"),
            (r"{\ae}", "æ"),
            (r"{\AE}", "Æ"),
            (r"{\oe}", "œ"),
            (r"{\OE}", "Œ"),
        ] {
            if s.contains(pat) {
                s = s.replace(pat, rep);
            }
        }

        // 4. Inline LaTeX Greek commands (`\alpha` -> `alpha`)
        s = INLINE_GREEK_RE.replace_all(&s, "$1").into_owned();
    }

    for &(pat, rep) in &[
        (r#"\&"#, "&"),
        (r#"\%"#, "%"),
        (r#"\_"#, "_"),
        (r#"\#"#, "#"),
        (r#"\$"#, "$"),
        (r#"~"#, " "),
        ("---", "—"),
        ("--", "–"),
    ] {
        if s.contains(pat) {
            s = s.replace(pat, rep);
        }
    }

    // Strip common formatting wrappers like \emph{...}, \textbf{...}, \textit{...}, \textrm{...}
    for cmd in &[
        "\\emph{",
        "\\textbf{",
        "\\textit{",
        "\\textrm{",
        "\\texttt{",
        "\\textsc{",
        "\\textsf{",
        "\\mathrm{",
        "\\mathbf{",
        "\\mathcal{",
        "\\url{",
        "\\href{",
    ] {
        if s.contains(cmd) {
            s = s.replace(cmd, "{");
        }
    }

    // Light inline math cleanup for simple subscript/superscript expressions like `$L_2$` -> `L2`
    if s.contains('$') {
        static SIMPLE_INLINE_MATH_RE: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"\$([A-Za-z0-9]+)[_^]\{?([A-Za-z0-9+-]+)\}?\$$|\$([A-Za-z0-9]+)[_^]\{?([A-Za-z0-9+-]+)\}?\$").unwrap());
        s = SIMPLE_INLINE_MATH_RE
            .replace_all(&s, |caps: &regex::Captures| {
                let a = caps.get(1).or_else(|| caps.get(3)).map(|m| m.as_str()).unwrap_or("");
                let b = caps.get(2).or_else(|| caps.get(4)).map(|m| m.as_str()).unwrap_or("");
                format!("{}{}", a, b)
            })
            .into_owned();
    }

    // Remove remaining protective `{` and `}` (preserving escaped characters)
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && matches!(chars[i + 1], '{' | '}') {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c != '{' && c != '}' {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Folds ALL European accented, stroked, and ligature Latin characters (including non-NFD letters
/// like Polish `ł`, Nordic `ø`, Croatian `đ`, German `ß`, French `æ/œ`, Turkish `ı`, Spanish `ñ`,
/// Hungarian `ő/ű`, Czech/Slovenian `č/š/ž/ř`) and Unicode combining marks into canonical ASCII.
pub fn fold_latin_diacritics(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        // Skip Unicode combining diacritical marks (U+0300..=U+036F)
        if ('\u{0300}'..='\u{036F}').contains(&c) {
            continue;
        }
        match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǻ' | 'ạ' | 'ả'
            | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' | 'Ǎ' | 'Ǻ' | 'Ạ' | 'Ả' => {
                out.push(if c.is_uppercase() { 'A' } else { 'a' })
            }
            'æ' => out.push_str("ae"),
            'Æ' => out.push_str("AE"),
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' | 'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => {
                out.push(if c.is_uppercase() { 'C' } else { 'c' })
            }
            'ď' | 'đ' | 'ð' | 'Ď' | 'Đ' | 'Ð' => {
                out.push(if c.is_uppercase() { 'D' } else { 'd' })
            }
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ẹ' | 'ẻ' | 'ẽ'
            | 'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' | 'Ẹ' | 'Ẻ' | 'Ẽ' => {
                out.push(if c.is_uppercase() { 'E' } else { 'e' })
            }
            'ĝ' | 'ğ' | 'ġ' | 'ģ' | 'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => {
                out.push(if c.is_uppercase() { 'G' } else { 'g' })
            }
            'ĥ' | 'ħ' | 'Ĥ' | 'Ħ' => out.push(if c.is_uppercase() { 'H' } else { 'h' }),
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ị' | 'ỉ'
            | 'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' | 'Ǐ' | 'Ị' | 'Ỉ' => {
                out.push(if c.is_uppercase() { 'I' } else { 'i' })
            }
            'ĵ' | 'ȷ' | 'Ĵ' => out.push(if c.is_uppercase() { 'J' } else { 'j' }),
            'ķ' | 'Ķ' => out.push(if c.is_uppercase() { 'K' } else { 'k' }),
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' | 'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => {
                out.push(if c.is_uppercase() { 'L' } else { 'l' })
            }
            'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' | 'Ñ' | 'Ń' | 'Ņ' | 'Ň' => {
                out.push(if c.is_uppercase() { 'N' } else { 'n' })
            }
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ǿ' | 'ọ' | 'ỏ' | 'ơ'
            | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' | 'Ǒ' | 'Ǿ' | 'Ọ' | 'Ỏ' | 'Ơ' => {
                out.push(if c.is_uppercase() { 'O' } else { 'o' })
            }
            'œ' => out.push_str("oe"),
            'Œ' => out.push_str("OE"),
            'ŕ' | 'ŗ' | 'ř' | 'Ŕ' | 'Ŗ' | 'Ř' => {
                out.push(if c.is_uppercase() { 'R' } else { 'r' })
            }
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' => {
                out.push(if c.is_uppercase() { 'S' } else { 's' })
            }
            'ß' => out.push_str("ss"),
            'ţ' | 'ť' | 'ŧ' | 'ț' | 'Ţ' | 'Ť' | 'Ŧ' | 'Ț' => {
                out.push(if c.is_uppercase() { 'T' } else { 't' })
            }
            'þ' => out.push_str("th"),
            'Þ' => out.push_str("TH"),
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ụ' | 'ủ' | 'ư'
            | 'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' | 'Ǔ' | 'Ụ' | 'Ủ' | 'Ư' => {
                out.push(if c.is_uppercase() { 'U' } else { 'u' })
            }
            'ŵ' | 'Ŵ' => out.push(if c.is_uppercase() { 'W' } else { 'w' }),
            'ý' | 'ÿ' | 'ŷ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' | 'Ý' | 'Ÿ' | 'Ŷ' | 'Ỳ' => {
                out.push(if c.is_uppercase() { 'Y' } else { 'y' })
            }
            'ź' | 'ż' | 'ž' | 'Ź' | 'Ż' | 'Ž' => {
                out.push(if c.is_uppercase() { 'Z' } else { 'z' })
            }
            // Common Greek letters in scientific titles
            'α' => out.push_str("alpha"),
            'β' => out.push_str("beta"),
            'γ' | 'Γ' => out.push_str("gamma"),
            'δ' | 'Δ' => out.push_str("delta"),
            'ε' => out.push_str("epsilon"),
            'θ' | 'Θ' => out.push_str("theta"),
            'λ' | 'Λ' => out.push_str("lambda"),
            'μ' => out.push_str("mu"),
            'π' | 'Π' => out.push_str("pi"),
            'σ' | 'Σ' => out.push_str("sigma"),
            'τ' => out.push_str("tau"),
            'φ' | 'Φ' => out.push_str("phi"),
            'ω' | 'Ω' => out.push_str("omega"),
            other => out.push(other),
        }
    }
    out
}

/// Alternate Germanic/Nordic digraph transliteration (`ä->ae`, `ö->oe`, `ü->ue`, `ø->oe`, `å->aa`)
/// so `Müller` matches both `Muller` AND `Mueller`, and `Gödel` matches both `Godel` AND `Goedel`!
pub fn fold_germanic_digraphs(s: &str) -> String {
    let mut expanded = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        match c {
            'ä' | 'Ä' => expanded.push_str("ae"),
            'ö' | 'Ö' | 'ø' | 'Ø' => expanded.push_str("oe"),
            'ü' | 'Ü' => expanded.push_str("ue"),
            'å' | 'Å' => expanded.push_str("aa"),
            _ => expanded.push(c),
        }
    }
    fold_latin_diacritics(&expanded)
}

pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Canonical comparison key for titles: lowercase, Latin diacritics folded, `&` <-> `and` unified,
/// common British/American academic spellings unified, numbers/signs strictly preserved.
pub fn canonical_title_for_match(s: &str) -> String {
    let clean = fold_latin_diacritics(&strip_latex(s)).to_lowercase();
    let mut out = String::with_capacity(clean.len() + 8);
    for c in clean.chars() {
        if c == '&' {
            out.push_str(" and ");
        } else if c.is_alphanumeric() {
            out.push(c);
        } else if matches!(c, '.' | '+' | '-') {
            out.push(' ');
        } else if c.is_whitespace()
            || c.is_ascii_punctuation()
            || matches!(c, '–' | '—' | '：' | '，' | '’' | '‘' | '“' | '”' | '·')
        {
            out.push(' ');
        }
    }
    out.split_whitespace()
        .map(unify_uk_us_academic_token)
        .collect::<Vec<_>>()
        .join(" ")
}

fn unify_uk_us_academic_token(tok: &str) -> &str {
    match tok {
        "behaviour" => "behavior",
        "behaviours" => "behaviors",
        "behavioural" => "behavioral",
        "modelling" => "modeling",
        "modelled" => "modeled",
        "optimisation" => "optimization",
        "optimisations" => "optimizations",
        "optimise" => "optimize",
        "optimised" => "optimized",
        "optimising" => "optimizing",
        "analyse" => "analyze",
        "analysed" => "analyzed",
        "analysing" => "analyzing",
        "colour" => "color",
        "colours" => "colors",
        "centre" => "center",
        "centres" => "centers",
        "organisation" => "organization",
        "organisations" => "organizations",
        "generalisation" => "generalization",
        "generalisations" => "generalizations",
        "regularisation" => "regularization",
        "characterisation" => "characterization",
        "synchronisation" => "synchronization",
        "categorisation" => "categorization",
        "realisation" => "realization",
        "summarise" => "summarize",
        "summarising" => "summarizing",
        "recognise" => "recognize",
        "recognising" => "recognizing",
        "neighbour" => "neighbor",
        "neighbours" => "neighbors",
        "neighbourhood" => "neighborhood",
        "favour" => "favor",
        "labour" => "labor",
        "labelled" => "labeled",
        "labelling" => "labeling",
        "signalling" => "signaling",
        "travelling" => "traveling",
        other => other,
    }
}

/// Extracts all standalone numeric/version tokens from a title (e.g., `["2", "2"]` or `["2020"]` or `["v3"]`)
/// so `MultiWOZ 2.1` vs `MultiWOZ 2.2` or `Llama 2` vs `Llama 3` is NEVER auto-merged (Sec 4.2, A09)!
pub fn extract_title_numbers(s: &str) -> Vec<String> {
    static NUM_TOKEN_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)\b(?:v\d+(?:\.\d+)*|\d+(?:\.\d+)*)\b").unwrap());
    let clean = strip_latex(s).to_lowercase();
    NUM_TOKEN_RE
        .find_iter(&clean)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Strips trailing publisher series / volume / edition descriptors frequently appended to monograph titles
/// in library catalogs (e.g. `(Annals of Mathematics Studies)`, `(AM-17)`, `, Volume 17`, `, Vol. 2`, `(2nd ed.)`),
/// while preserving core model/dataset numbers (`MultiWOZ 2.1`, `Llama 2`, `GPT-4`).
pub fn strip_book_series_descriptors(s: &str) -> String {
    static SERIES_PAREN_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)[\s.]*\((?:[a-z]{2,6}\s*-\s*\d+|[^)]*(?:annals|studies|series|monographs|lecture notes|graduate texts|tracts|library|collection|edition|\bed\.|vol\.|volume)[^)]*)\)\s*$").unwrap()
    });
    static TRAILING_VOL_ED_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(?:[,.;:\s]+(?:volume|vol\.?|tome|band|bd\.?|part|pt\.?)\s+\d+|[,.;:\s]+\d+(?:st|nd|rd|th)\s+ed(?:ition|\.)?)\s*$").unwrap()
    });
    static TRAILING_BRACKET_TRANS_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"\s*\[[^\]]{8,}\]\s*$").unwrap()
    });

    let mut cur = collapse_ws(&strip_latex(s));
    if cur.find('[').unwrap_or(0) >= 12 {
        let stripped_b = TRAILING_BRACKET_TRANS_RE.replace(&cur, "").trim().to_string();
        if stripped_b.len() >= 10 {
            cur = stripped_b;
        }
    }
    for _ in 0..4 {
        let next1 = SERIES_PAREN_RE.replace(&cur, "").trim().to_string();
        let next2 = TRAILING_VOL_ED_RE.replace(&next1, "").trim().to_string();
        if next2 == cur || next2.len() < 5 {
            break;
        }
        cur = next2;
    }
    cur.trim_end_matches('.').trim().to_string()
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        if !out.contains(&it) {
            out.push(it);
        }
    }
    out
}

/// Semantic title version-number compatibility check:
/// - Blocks genuine version/dataset/model differences (`MultiWOZ 2.1` vs `2.2`, `Llama 2` vs `3`, `v1` vs `v2`);
/// - Allows repeated identical series/volume numbers (`(AM-17)` vs `(AM-17), Volume 17` -> both `["17"]`)
///   and publisher-appended series volume tags (`Title` vs `Title (AM-17), Volume 17`).
pub fn title_numbers_compatible(a: &str, b: &str) -> bool {
    let raw_a = extract_title_numbers(a);
    let raw_b = extract_title_numbers(b);
    if raw_a == raw_b {
        return true;
    }
    if dedup_preserve_order(raw_a) == dedup_preserve_order(raw_b) {
        return true;
    }
    let core_a = strip_book_series_descriptors(a);
    let core_b = strip_book_series_descriptors(b);
    dedup_preserve_order(extract_title_numbers(&core_a))
        == dedup_preserve_order(extract_title_numbers(&core_b))
}

/// Strips redundant outer BibTeX case-protection braces (`{{On the theory...}}` -> `On the theory...`)
/// for clean UI presentation while leaving inner LaTeX commands intact.
pub fn strip_outer_protective_braces(raw: &str) -> String {
    let mut s = raw.trim();
    while s.len() >= 2 && s.starts_with('{') && s.ends_with('}') {
        let inner = &s[1..s.len() - 1];
        let mut depth = 0i32;
        let mut balanced = true;
        for ch in inner.chars() {
            if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
                if depth < 0 {
                    balanced = false;
                    break;
                }
            }
        }
        if balanced && depth == 0 {
            s = inner.trim();
        } else {
            break;
        }
    }
    s.to_string()
}

pub fn normalize_pages(raw: &str) -> String {
    let stripped = strip_latex(raw);
    let trimmed = stripped
        .trim()
        .trim_start_matches("pp.")
        .trim_start_matches("pp")
        .trim_start_matches("p.")
        .trim();
    let unified = trimmed
        .replace('—', "-")
        .replace('–', "-")
        .replace('−', "-")
        .replace("--", "-");
    unified
        .split('-')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn extract_four_digit_year(raw: &str) -> Option<String> {
    static YEAR_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"\b(1[4-9]\d{2}|20\d{2})\b").unwrap());
    YEAR_RE.find(raw).map(|m| m.as_str().to_string())
}

pub fn normalize_doi_str(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_start_matches("https://doi.org/")
        .trim_start_matches("http://doi.org/")
        .trim_start_matches("https://dx.doi.org/")
        .trim_start_matches("http://dx.doi.org/")
        .trim_start_matches("doi:")
        .trim_start_matches("DOI:")
        .trim();
    DOI_RE.captures(cleaned).map(|cap| {
        cap[1]
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | '}' | ')'))
            .to_lowercase()
    })
}

/// Parses BibTeX `author` strings respecting top-level ` and `, `{Corporate Author}` braces,
/// `and others` truncation, `Last, First` vs `First Last`, particles, and initials (Sec 3.5, A08).
pub fn parse_bibtex_authors(raw_authors: &str) -> Vec<AuthorName> {
    let parts = split_bibtex_authors_and(raw_authors);
    let mut out = Vec::new();
    for p in parts {
        let trimmed = p.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("others") {
            out.push(AuthorName {
                raw: trimmed.to_string(),
                family: "others".to_string(),
                given: String::new(),
                normalized_full: "others".to_string(),
                initials: String::new(),
                is_institution: false,
                is_others: true,
            });
            continue;
        }

        // Single outer brace covering entire author token without comma indicates institution/corporate author
        let is_institution = trimmed.starts_with('{')
            && trimmed.ends_with('}')
            && !trimmed[1..trimmed.len() - 1].contains('{')
            && !trimmed.contains(',');

        let clean = collapse_ws(&strip_latex(trimmed));
        if is_institution {
            let norm = clean.to_lowercase();
            out.push(AuthorName {
                raw: trimmed.to_string(),
                family: clean.clone(),
                given: String::new(),
                normalized_full: norm,
                initials: String::new(),
                is_institution: true,
                is_others: false,
            });
            continue;
        }

        let (family, given) = if let Some(comma_idx) = clean.find(',') {
            let fam = clean[..comma_idx].trim().to_string();
            let rest = clean[comma_idx + 1..].trim();
            // Handle `von Last, Jr., First`
            let giv = if let Some(second_comma) = rest.find(',') {
                rest[second_comma + 1..].trim().to_string()
            } else {
                rest.to_string()
            };
            (fam, giv)
        } else {
            let tokens: Vec<&str> = clean.split_whitespace().collect();
            if tokens.len() <= 1 {
                (clean.clone(), String::new())
            } else {
                // Keep lowercase name particles (van, von, de, del, la, der) attached to surname
                let mut split_at = tokens.len() - 1;
                while split_at > 1 {
                    let prev = tokens[split_at - 1];
                    if matches!(
                        prev.to_ascii_lowercase().as_str(),
                        "van" | "von" | "de" | "del" | "della" | "der" | "den" | "la" | "le" | "da" | "dos" | "al"
                    ) {
                        split_at -= 1;
                    } else {
                        break;
                    }
                }
                let giv = tokens[..split_at].join(" ");
                let fam = tokens[split_at..].join(" ");
                (fam, giv)
            }
        };

        let initials: String = fold_latin_diacritics(&given)
            .split(|c: char| c.is_whitespace() || c == '.' || c == '-')
            .flat_map(|seg| {
                // Split contiguous 2..=4 uppercase initials (e.g. `JA` -> `J`, `A`; `VM` -> `V`, `M`; `JFA` -> `J`, `F`, `A`)
                let alpha: Vec<char> = seg.chars().filter(|c| c.is_alphabetic()).collect();
                if (2..=4).contains(&alpha.len()) && alpha.iter().all(|c| c.is_ascii_uppercase()) {
                    alpha
                } else {
                    alpha.into_iter().take(1).collect()
                }
            })
            .map(|c| c.to_lowercase().next().unwrap_or(c))
            .collect();

        let norm_family = normalize_name_token(&family);
        let norm_given = normalize_name_token(&given);
        let normalized_full = if norm_given.is_empty() {
            norm_family.clone()
        } else {
            format!("{} {}", norm_given, norm_family)
        };

        out.push(AuthorName {
            raw: trimmed.to_string(),
            family,
            given,
            normalized_full,
            initials,
            is_institution: false,
            is_others: false,
        });
    }
    out
}

pub fn normalize_name_token(s: &str) -> String {
    let folded = fold_latin_diacritics(&strip_latex(s)).to_lowercase();
    let tokens: Vec<String> = folded
        .chars()
        .map(|c| {
            if c == '-' || c == '–' || c == '\'' || c == '’' || c == '.' {
                ' '
            } else {
                c
            }
        })
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .filter(|tok| !matches!(*tok, "jr" | "sr" | "ii" | "iii" | "iv"))
        .map(|s| s.to_string())
        .collect();
    tokens.join(" ")
}

fn normalize_name_token_germanic(s: &str) -> String {
    let folded = fold_germanic_digraphs(&strip_latex(s)).to_lowercase();
    folded
        .chars()
        .map(|c| {
            if c == '-' || c == '–' || c == '\'' || c == '’' || c == '.' {
                ' '
            } else {
                c
            }
        })
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .filter(|tok| !matches!(*tok, "jr" | "sr" | "ii" | "iii" | "iv"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    let m = ca.len();
    let n = cb.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in 0..=m {
        dp[i][0] = i;
    }
    for j in 0..=n {
        dp[0][j] = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(ca[i - 1] != cb[j - 1]);
            let mut best = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && ca[i - 1] == cb[j - 2] && ca[i - 2] == cb[j - 1] {
                best = best.min(dp[i - 2][j - 2] + 1);
            }
            dp[i][j] = best;
        }
    }
    dp[m][n]
}

/// Converts ISBN-10 to ISBN-13 (`978` prefix) so 10-digit and 13-digit editions match deterministically.
pub fn isbn10_to_isbn13(isbn10: &str) -> Option<String> {
    let clean: Vec<char> = isbn10
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if clean.len() != 10 || !clean[..9].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut digits = vec![9u32, 7, 8];
    for &c in &clean[..9] {
        digits.push(c.to_digit(10)?);
    }
    let sum: u32 = digits
        .iter()
        .enumerate()
        .map(|(idx, &d)| if idx % 2 == 0 { d } else { d * 3 })
        .sum();
    let check = (10 - (sum % 10)) % 10;
    let mut out: String = digits.into_iter().map(|d| char::from_digit(d, 10).unwrap()).collect();
    out.push(char::from_digit(check, 10).unwrap());
    Some(out)
}

pub fn isbns_equivalent(a_raw: &str, b_raw: &str) -> bool {
    let a: String = a_raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    let b: String = b_raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let a13 = if a.len() == 10 { isbn10_to_isbn13(&a) } else { Some(a) };
    let b13 = if b.len() == 10 { isbn10_to_isbn13(&b) } else { Some(b) };
    match (a13, b13) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

pub fn normalize_edition_number(raw: &str) -> Option<u32> {
    let clean = strip_latex(raw).to_ascii_lowercase();
    for tok in clean.split(|c: char| !c.is_ascii_alphanumeric()) {
        if tok.is_empty() {
            continue;
        }
        if let Ok(n) = tok
            .trim_end_matches("st")
            .trim_end_matches("nd")
            .trim_end_matches("rd")
            .trim_end_matches("th")
            .parse::<u32>()
        {
            if n >= 1 && n <= 50 {
                return Some(n);
            }
        }
        let word_n = match tok {
            "first" => Some(1),
            "second" => Some(2),
            "third" => Some(3),
            "fourth" => Some(4),
            "fifth" => Some(5),
            "sixth" => Some(6),
            "seventh" => Some(7),
            "eighth" => Some(8),
            "ninth" => Some(9),
            "tenth" => Some(10),
            _ => None,
        };
        if word_n.is_some() {
            return word_n;
        }
    }
    None
}

fn split_bibtex_authors_and(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            let after = i + 1;
            if after >= bytes.len() {
                break;
            }
            let next_len = s[after..]
                .chars()
                .next()
                .map(|ch| ch.len_utf8())
                .unwrap_or(1);
            i = after + next_len;
            continue;
        }
        if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth = (depth - 1).max(0);
        } else if depth == 0 && c.is_ascii_whitespace() && i + 5 <= bytes.len() {
            // Match `<ws>and<ws>` purely on `&[u8]` so multi-byte UTF-8 authors NEVER trigger mid-char string slice panics!
            if bytes[i + 1..i + 4].eq_ignore_ascii_case(b"and")
                && bytes[i + 4].is_ascii_whitespace()
            {
                parts.push(&s[start..i]);
                i += 5;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start <= bytes.len() {
        parts.push(&s[start..]);
    }
    parts
}

/// Extracts DOI, arXiv (with explicit vN if present), ACL Anthology ID, OpenReview ID, and DBLP key,
/// preserving conflicting IDs across fields (Sec 4.1 R1).
pub fn extract_identifiers(raw_fields: &BTreeMap<String, String>) -> ExtractedIds {
    let mut ids = ExtractedIds::default();
    let mut all_dois: Vec<String> = Vec::new();

    if let Some(d) = raw_fields.get("doi").and_then(|v| normalize_doi_str(v)) {
        all_dois.push(d);
    }

    for field in &["url", "ee", "howpublished", "note"] {
        if let Some(val) = raw_fields.get(*field) {
            for m in URL_EXTRACT_RE.find_iter(val) {
                let u = m
                    .as_str()
                    .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ')'))
                    .to_string();
                if !ids.urls.contains(&u) {
                    ids.urls.push(u);
                }
            }
            if let Some(d) = normalize_doi_str(val) {
                if !all_dois.contains(&d) {
                    all_dois.push(d);
                }
            }
        }
    }

    if let Some(first_doi) = all_dois.first().cloned() {
        ids.doi = Some(first_doi.clone());
        for extra in all_dois.iter().skip(1) {
            // Ignore `10.48550/arxiv...` vs formal DOI as simple preprint auxiliary link unless both are formal DOIs
            ids.extra_dois.push(extra.clone());
            if !extra.starts_with("10.48550/arxiv.") && !first_doi.starts_with("10.48550/arxiv.") {
                ids.conflicting_ids
                    .push(format!("Multiple distinct DOIs in entry: {} vs {}", first_doi, extra));
            }
        }
    }

    // arXiv ID from `eprint`, `doi` (`10.48550/arXiv.*`), `url`, `journal` (`arXiv:1810.04805`), `note`
    let arxiv_search_fields = ["eprint", "url", "doi", "journal", "note", "howpublished"];
    for f in arxiv_search_fields {
        if let Some(val) = raw_fields.get(f) {
            let is_eprint_with_arxiv_prefix = f == "eprint"
                && raw_fields
                    .get("archiveprefix")
                    .map(|p| p.eq_ignore_ascii_case("arxiv"))
                    .unwrap_or(true);

            if is_eprint_with_arxiv_prefix || val.to_ascii_lowercase().contains("arxiv") {
                if let Some(cap) = ARXIV_NEW_RE.captures(val) {
                    let base = cap[1].to_string();
                    let ver = cap.get(2).map(|m| m.as_str().to_ascii_lowercase());
                    record_or_check_arxiv(&mut ids, base, ver);
                } else if let Some(cap) = ARXIV_OLD_RE.captures(val) {
                    let base = cap[1].to_ascii_lowercase();
                    let ver = cap.get(2).map(|m| m.as_str().to_ascii_lowercase());
                    record_or_check_arxiv(&mut ids, base, ver);
                }
            }
        }
    }

    // ACL Anthology ID from URL or `10.18653/v1/<ACL_ID>` DOI
    for f in &["url", "doi", "note", "ee"] {
        if let Some(val) = raw_fields.get(*f) {
            if let Some(cap) = ACL_URL_RE.captures(val) {
                let acl = cap[1].to_string();
                if let Some(existing) = &ids.acl_id {
                    if !existing.eq_ignore_ascii_case(&acl) {
                        ids.conflicting_ids
                            .push(format!("Conflicting ACL IDs: {} vs {}", existing, acl));
                    }
                } else {
                    ids.acl_id = Some(acl);
                }
            }
        }
    }

    // OpenReview ID
    for f in &["url", "note", "howpublished"] {
        if let Some(val) = raw_fields.get(*f) {
            if let Some(cap) = OPENREVIEW_RE.captures(val) {
                ids.openreview_id = Some(cap[1].to_string());
            }
        }
    }

    // DBLP record key
    for f in &["url", "biburl", "note"] {
        if let Some(val) = raw_fields.get(*f) {
            if let Some(cap) = DBLP_REC_RE.captures(val) {
                let key = cap[1].trim_start_matches("bibtex/").to_string();
                ids.dblp_key = Some(key);
            }
        }
    }

    if let Some(isbn) = raw_fields.get("isbn") {
        let clean_isbn: String = isbn
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        if !clean_isbn.is_empty() {
            ids.isbn = Some(clean_isbn);
        }
    }

    ids
}

pub fn extract_base_arxiv_id(raw: &str) -> Option<String> {
    if let Some(cap) = ARXIV_NEW_RE.captures(raw) {
        return Some(cap[1].to_string());
    }
    if let Some(cap) = ARXIV_OLD_RE.captures(raw) {
        return Some(cap[1].to_ascii_lowercase());
    }
    None
}

fn record_or_check_arxiv(ids: &mut ExtractedIds, base: String, ver: Option<String>) {
    if let Some(existing) = &ids.arxiv_id {
        if !existing.eq_ignore_ascii_case(&base) {
            ids.conflicting_ids
                .push(format!("Conflicting arXiv IDs: {} vs {}", existing, base));
        } else if ids.arxiv_version.is_none() && ver.is_some() {
            ids.arxiv_version = ver;
        }
    } else {
        ids.arxiv_id = Some(base);
        ids.arxiv_version = ver;
    }
}

/// Classifies resource type using BibTeX `@type` refined by container and identifiers (Sec 3.6).
pub fn classify_resource(
    raw_type: &str,
    norm_fields: &BTreeMap<String, String>,
    ids: &ExtractedIds,
) -> ResourceCategory {
    let t = raw_type.to_ascii_lowercase();
    let journal = norm_fields
        .get("journal")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let booktitle = norm_fields
        .get("booktitle")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let howpub = norm_fields
        .get("howpublished")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let is_preprint_container = journal.contains("arxiv")
        || journal.starts_with("corr")
        || journal.contains("biorxiv")
        || journal.contains("medrxiv")
        || journal.contains("ssrn");

    match t.as_str() {
        "dataset" => return ResourceCategory::Dataset,
        "software" | "code" => return ResourceCategory::Software,
        "online" | "webpage" | "www" => {
            if ids.arxiv_id.is_some() {
                return ResourceCategory::Preprint;
            }
            return ResourceCategory::Webpage;
        }
        "book" | "proceedings" | "manual" | "phdthesis" | "mastersthesis" | "thesis" => {
            return ResourceCategory::Book
        }
        "incollection" | "inbook" => return ResourceCategory::BookChapter,
        "inproceedings" | "conference" => return ResourceCategory::ConferencePaper,
        "article" => {
            if is_preprint_container || (journal.is_empty() && ids.arxiv_id.is_some()) {
                return ResourceCategory::Preprint;
            }
            return ResourceCategory::JournalPaper;
        }
        "unpublished" | "techreport" | "report" => return ResourceCategory::Preprint,
        "misc" => {
            if ids.arxiv_id.is_some() || is_preprint_container {
                return ResourceCategory::Preprint;
            }
            if !booktitle.is_empty() {
                return ResourceCategory::ConferencePaper;
            }
            if !journal.is_empty() {
                return ResourceCategory::JournalPaper;
            }
            if howpub.contains("github.com") {
                return ResourceCategory::Software;
            }
            let has_scholarly_title_and_author = norm_fields
                .get("title")
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
                && norm_fields
                    .get("author")
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
            if has_scholarly_title_and_author {
                return ResourceCategory::Preprint;
            }
            if !ids.urls.is_empty() && ids.doi.is_none() {
                return ResourceCategory::Webpage;
            }
            return ResourceCategory::Unknown;
        }
        _ => {
            if !booktitle.is_empty() {
                ResourceCategory::ConferencePaper
            } else if !journal.is_empty() {
                if is_preprint_container {
                    ResourceCategory::Preprint
                } else {
                    ResourceCategory::JournalPaper
                }
            } else if ids.arxiv_id.is_some() {
                ResourceCategory::Preprint
            } else {
                ResourceCategory::Unknown
            }
        }
    }
}

/// Detects when `cand_title` appends a paratext/commentary/editorial/review/erratum subtitle
/// that `input_title` did NOT cite (e.g. `"... : Einleitung und Inhaltsübersicht"`, `"... : Book Review"`,
/// `"... : Commentary"`, `"... : Erratum"`), preventing modern introductions or commentaries from hijacking historical papers!
pub fn has_unmatched_paratext_subtitle(input_raw: &str, cand_raw: &str) -> bool {
    let in_clean = collapse_ws(&strip_latex(input_raw));
    let cand_clean = collapse_ws(&strip_latex(cand_raw));
    let (_, in_sub) = split_main_and_subtitle(&in_clean);
    let (_, cand_sub) = split_main_and_subtitle(&cand_clean);
    let Some(sub) = cand_sub else {
        return false;
    };
    if in_sub.is_some() {
        return false;
    }
    let sl = fold_latin_diacritics(sub).to_ascii_lowercase();
    let paratext_markers: &[&str] = &[
        "einleitung",
        "inhaltsubersicht",
        "inhaltsverzeichnis",
        "vorwort",
        "nachwort",
        "kommentar",
        "rezension",
        "erratum",
        "corrigendum",
        "retraction",
        "addendum",
        "comment on",
        "comments on",
        "reply to",
        "response to",
        "book review",
        "review of",
        "foreword",
        "afterword",
        "preface",
        "editorial",
        "table of contents",
    ];
    paratext_markers.iter().any(|m| sl.contains(m))
}

/// Evaluates whether two titles refer to the same work when one database omitted the subtitle after `:`
/// (e.g. `"Designing for interest and novelty: Motivating design agents"` vs `"Designing for Interest and Novelty"`).
/// Strictly refuses if BOTH titles have subtitles that disagree (preventing `"BERT: Paper A"` == `"BERT: Paper B"`),
/// refuses if the candidate adds a paratext/commentary/introduction/erratum subtitle (`has_unmatched_paratext_subtitle`),
/// and requires the shared main title to be substantive (>= 4 words or >= 24 chars) with identical numbers!
pub fn titles_match_with_optional_subtitle(a_raw: &str, b_raw: &str) -> bool {
    if has_unmatched_paratext_subtitle(a_raw, b_raw)
        || has_unmatched_paratext_subtitle(b_raw, a_raw)
    {
        return false;
    }
    let a_clean = collapse_ws(&strip_latex(a_raw));
    let b_clean = collapse_ws(&strip_latex(b_raw));
    let a_split = split_main_and_subtitle(&a_clean);
    let b_split = split_main_and_subtitle(&b_clean);

    let (main_with_sub, plain_without_sub) = match (a_split, b_split) {
        ((ma, Some(_)), (mb, None)) => (ma, mb),
        ((ma, None), (mb, Some(_))) => (mb, ma),
        _ => return false, // Either neither has a subtitle, or BOTH have subtitles (must compare full titles!)
    };

    let norm_m1 = canonical_title_for_match(main_with_sub);
    let norm_m2 = canonical_title_for_match(plain_without_sub);
    let word_count = norm_m2.split_whitespace().count();
    if word_count < 4 && norm_m2.chars().count() < 24 {
        return false;
    }
    if !title_numbers_compatible(main_with_sub, plain_without_sub) {
        return false;
    }
    if norm_m1 == norm_m2 {
        return true;
    }
    let f1 = token_f1(&norm_m1, &norm_m2);
    let dice = bigram_dice(&norm_m1, &norm_m2);
    0.5 * (f1 + dice) >= 0.96
}

fn split_main_and_subtitle(s: &str) -> (&str, Option<&str>) {
    for sep in &[":", " — ", " - "] {
        if let Some(idx) = s.find(sep) {
            let main = s[..idx].trim();
            let sub = s[idx + sep.len()..].trim();
            if !main.is_empty() && !sub.is_empty() {
                return (main, Some(sub));
            }
        }
    }
    (s, None)
}

/// Computes character Dice similarity + token F1 mean (`0.0..=1.0`) for normalized titles (Sec 4.2).
pub fn title_similarity(a_raw: &str, b_raw: &str) -> f64 {
    let a = canonical_title_for_match(a_raw);
    let b = canonical_title_for_match(b_raw);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let f1 = token_f1(&a, &b);
    let dice = bigram_dice(&a, &b);
    let mut best_sim = 0.5 * (f1 + dice);
    if best_sim < 0.94 && titles_match_with_optional_subtitle(a_raw, b_raw) {
        best_sim = 0.94;
    }
    if best_sim < 0.96 && title_numbers_compatible(a_raw, b_raw) {
        let sa = canonical_title_for_match(&strip_book_series_descriptors(a_raw));
        let sb = canonical_title_for_match(&strip_book_series_descriptors(b_raw));
        if !sa.is_empty() && !sb.is_empty() && (sa != a || sb != b) {
            let core_sim = if sa == sb {
                0.98
            } else {
                0.5 * (token_f1(&sa, &sb) + bigram_dice(&sa, &sb)) * 0.98
            };
            if core_sim > best_sim {
                best_sim = core_sim;
            }
        }
    }
    best_sim
}

fn token_f1(a: &str, b: &str) -> f64 {
    let ta: Vec<&str> = a.split_whitespace().collect();
    let tb: Vec<&str> = b.split_whitespace().collect();
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let set_a: BTreeSet<&str> = ta.iter().copied().collect();
    let set_b: BTreeSet<&str> = tb.iter().copied().collect();
    let inter = set_a.intersection(&set_b).count() as f64;
    if inter == 0.0 {
        return 0.0;
    }
    let p = inter / (set_a.len() as f64);
    let r = inter / (set_b.len() as f64);
    2.0 * p * r / (p + r)
}

fn bigram_dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    if ca.len() < 2 || cb.len() < 2 {
        return if a == b { 1.0 } else { 0.0 };
    }
    let mut bg_a: BTreeMap<(char, char), usize> = BTreeMap::new();
    for w in ca.windows(2) {
        *bg_a.entry((w[0], w[1])).or_insert(0) += 1;
    }
    let mut bg_b: BTreeMap<(char, char), usize> = BTreeMap::new();
    for w in cb.windows(2) {
        *bg_b.entry((w[0], w[1])).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for (k, &va) in &bg_a {
        if let Some(&vb) = bg_b.get(k) {
            overlap += va.min(vb);
        }
    }
    (2.0 * overlap as f64) / ((ca.len() - 1 + cb.len() - 1) as f64)
}

/// Ordered author sequence F1 (`0.0..=1.0`), accounting for exact surname + given/initial compatibility.
pub fn author_sequence_f1(a: &[AuthorName], b: &[AuthorName]) -> f64 {
    let a_has_others = a.iter().any(|x| x.is_others);
    let b_has_others = b.iter().any(|x| x.is_others);
    let real_a: Vec<&AuthorName> = a.iter().filter(|x| !x.is_others).collect();
    let real_b: Vec<&AuthorName> = b.iter().filter(|x| !x.is_others).collect();
    if real_a.is_empty() || real_b.is_empty() {
        return 0.0;
    }

    let mut matched = 0.0;
    let mut used_b = vec![false; real_b.len()];
    for (idx_a, auth_a) in real_a.iter().enumerate() {
        // Prefer matching at same position first (ordered sequence credit)
        if idx_a < real_b.len() && !used_b[idx_a] {
            if authors_compatible(auth_a, real_b[idx_a]) {
                used_b[idx_a] = true;
                matched += 1.0;
                continue;
            } else if authors_compatible_near_typo(auth_a, real_b[idx_a]) {
                used_b[idx_a] = true;
                matched += 0.92;
                continue;
            }
        }
        for (idx_b, auth_b) in real_b.iter().enumerate() {
            if !used_b[idx_b] && authors_compatible(auth_a, auth_b) {
                used_b[idx_b] = true;
                matched += 0.85; // Order swap penalty
                break;
            }
        }
    }

    let p = matched / (real_a.len() as f64);
    // When `and others` explicitly truncates the list, evaluate recall against the stated prefix
    // with a slight truncation factor (0.92) rather than treating `et al.` on an 8+ author paper as an author contradiction!
    if a_has_others && real_a.len() < real_b.len() {
        return (p * 0.92).min(1.0);
    }
    if b_has_others && real_b.len() < real_a.len() {
        let r = matched / (real_b.len() as f64);
        return (r * 0.92).min(1.0);
    }

    let r = matched / (real_b.len() as f64);
    if p + r == 0.0 {
        0.0
    } else {
        (2.0 * p * r / (p + r)).min(1.0)
    }
}

/// Canonicalizes common Slavic/European cross-romanization variants in academic names
/// (e.g. `Liapounoff` <-> `Lyapunov`, `Markoff` <-> `Markov`, `Chebysheff` <-> `Chebyshev`,
/// `Minkowsky` <-> `Minkowski`, `Alexandr` <-> `Aleksandr` <-> `Alexander`).
fn fold_romanization_token(tok: &str) -> String {
    let mut s = tok.to_ascii_lowercase();
    if matches!(s.as_str(), "alexandr" | "aleksandr" | "alexander" | "alexandre") {
        return "alexandr".to_string();
    }
    if matches!(s.as_str(), "mikhail" | "michail" | "mihail") {
        return "mikhail".to_string();
    }
    if matches!(
        s.as_str(),
        "mikhailovich" | "michailovich" | "mihailovich" | "mikhaylovich" | "michajlovic"
    ) {
        return "mikhailovich".to_string();
    }
    if matches!(s.as_str(), "dmitry" | "dmitri" | "dmitrij" | "dimitri") {
        return "dmitri".to_string();
    }
    if matches!(s.as_str(), "sergey" | "sergei" | "sergej") {
        return "sergei".to_string();
    }
    if matches!(s.as_str(), "andrey" | "andrei" | "andrej") {
        return "andrei".to_string();
    }
    if matches!(s.as_str(), "nikolay" | "nikolai" | "nikolaj") {
        return "nikolai".to_string();
    }

    s = s
        .replace("liapoun", "lyapun")
        .replace("ljapun", "lyapun")
        .replace("liapun", "lyapun")
        .replace("tchebych", "chebysh")
        .replace("tchebysh", "chebysh")
        .replace("ou", "u");

    if s.len() >= 5 {
        if let Some(stem) = s.strip_suffix("off") {
            s = format!("{}ov", stem);
        } else if let Some(stem) = s.strip_suffix("eff") {
            s = format!("{}ev", stem);
        } else if let Some(stem) = s.strip_suffix("skii") {
            s = format!("{}ski", stem);
        } else if let Some(stem) = s.strip_suffix("skij") {
            s = format!("{}ski", stem);
        } else if let Some(stem) = s.strip_suffix("skiy") {
            s = format!("{}ski", stem);
        } else if let Some(stem) = s.strip_suffix("sky") {
            s = format!("{}ski", stem);
        } else if let Some(stem) = s.strip_suffix("itch") {
            s = format!("{}ich", stem);
        }
    }
    s
}

fn fold_romanization_phrase(phrase: &str) -> String {
    normalize_name_token(phrase)
        .split_whitespace()
        .filter(|t| !matches!(*t, "von" | "van" | "de" | "del" | "der" | "la" | "le"))
        .map(fold_romanization_token)
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_all_initials_given(raw_given: &str) -> bool {
    let clean = fold_latin_diacritics(&strip_latex(raw_given));
    let segs: Vec<&str> = clean
        .split(|c: char| c.is_whitespace() || c == '.' || c == '-')
        .filter(|s| !s.is_empty())
        .collect();
    !segs.is_empty()
        && segs.iter().all(|seg| {
            let chars: Vec<char> = seg.chars().filter(|c| c.is_alphabetic()).collect();
            chars.len() == 1
                || ((2..=4).contains(&chars.len()) && chars.iter().all(|c| c.is_ascii_uppercase()))
        })
}

/// Detects modern Print-on-Demand (POD) / public-domain facsimile reprint platforms & imprints
/// (both by structural POD keywords and known mass-digitization POD conglomerates).
pub fn is_pod_or_facsimile_reprint_publisher(raw: &str) -> bool {
    let l = fold_latin_diacritics(&decode_html_entities(raw)).to_ascii_lowercase();
    let pod_patterns: &[&str] = &[
        "creative media partners",
        "createspace",
        "independently published",
        "independent publishing platform",
        "print on demand",
        "books on demand",
        "facsimile",
        "wentworth press",
        "legare street",
        "franklin classics",
        "palala press",
        "andesite press",
        "arkose press",
        "sagwan press",
        "trieste publishing",
        "scholar select",
        "chershire",
        "kessinger",
        "nabu press",
        "forgotten books",
        "bibliobazaar",
        "bibliolife",
        "general books",
        "hardpress",
        "hansebooks",
        "good press",
        "alpha edition",
        "classic reprint",
        "reprint services",
        "literary licensing",
        "elibron",
        "adamant media",
    ];
    pod_patterns.iter().any(|pat| l.contains(pat))
}

pub fn surnames_equivalent(fam_raw_a: &str, fam_raw_b: &str) -> bool {
    let fam_a = normalize_name_token(fam_raw_a);
    let fam_b = normalize_name_token(fam_raw_b);
    if fam_a.is_empty() || fam_b.is_empty() {
        return false;
    }
    if fam_a == fam_b || fam_a.replace(' ', "") == fam_b.replace(' ', "") {
        return true;
    }
    // Check Germanic/Nordic digraph equivalence (`Müller` <-> `Mueller` / `Muller`)
    let dg_a = normalize_name_token_germanic(fam_raw_a);
    let dg_b = normalize_name_token_germanic(fam_raw_b);
    if dg_a == dg_b || dg_a == fam_b || fam_a == dg_b {
        return true;
    }
    // Check Slavic/European cross-romanization & particle equivalence (`Liapounoff` <-> `Lyapunov`, `von Planck` <-> `Planck`)
    let rom_a = fold_romanization_phrase(fam_raw_a);
    let rom_b = fold_romanization_phrase(fam_raw_b);
    !rom_a.is_empty() && rom_a == rom_b
}

pub fn given_names_compatible(a: &AuthorName, b: &AuthorName) -> bool {
    let giv_a = normalize_name_token(&a.given);
    let giv_b = normalize_name_token(&b.given);
    if giv_a.is_empty() || giv_b.is_empty() || giv_a == giv_b {
        return true;
    }
    let dg_a = normalize_name_token_germanic(&a.given);
    let dg_b = normalize_name_token_germanic(&b.given);
    if dg_a == dg_b || dg_a == giv_b || giv_a == dg_b {
        return true;
    }
    let rom_a = fold_romanization_phrase(&a.given);
    let rom_b = fold_romanization_phrase(&b.given);
    if !rom_a.is_empty() && rom_a == rom_b {
        return true;
    }
    if !a.initials.is_empty() && !b.initials.is_empty() {
        let ca: Vec<char> = a.initials.chars().collect();
        let cb: Vec<char> = b.initials.chars().collect();
        let min_chars = ca.len().min(cb.len());
        let a_init_only = is_all_initials_given(&a.given);
        let b_init_only = is_all_initials_given(&b.given);
        if min_chars >= 1 && ca[..min_chars] == cb[..min_chars] {
            let first_tok_a = rom_a.split_whitespace().next().unwrap_or("");
            let first_tok_b = rom_b.split_whitespace().next().unwrap_or("");
            if a_init_only || b_init_only || first_tok_a == first_tok_b {
                return true;
            }
        }
        // Handle German/French nobiliary preposition OCR'd into uppercase initials (e.g. `"Von M. Planck"` -> `"Planck, VM"` vs `"Max Planck"`)
        if a_init_only && ca.len() >= 2 && ca[0] == 'v' && ca[1..].starts_with(&cb[..1]) {
            return true;
        }
        if b_init_only && cb.len() >= 2 && cb[0] == 'v' && cb[1..].starts_with(&ca[..1]) {
            return true;
        }
    }
    false
}

pub fn authors_compatible(a: &AuthorName, b: &AuthorName) -> bool {
    surnames_equivalent(&a.family, &b.family) && given_names_compatible(a, b)
}

/// Allows single-character Damerau-Levenshtein typo tolerance on long surnames (>= 6 chars)
/// ONLY during candidate retrieval/scoring so a 1-char typo doesn't prevent finding the paper!
pub fn authors_compatible_near_typo(a: &AuthorName, b: &AuthorName) -> bool {
    if !given_names_compatible(a, b) {
        return false;
    }
    let fa = normalize_name_token(&a.family).replace(' ', "");
    let fb = normalize_name_token(&b.family).replace(' ', "");
    if fa.chars().count() >= 6 && fb.chars().count() >= 6 {
        damerau_levenshtein(&fa, &fb) <= 1
    } else {
        false
    }
}

/// Immediate offline local deduplication (Section 4.3):
/// 1. `DUPLICATE_BIBKEY`: exact BibKey collision (even if different papers).
/// 2. `LOCAL_SUSPECTED`: identical normalized strong ID (when titles don't conflict) OR title+author >= 0.96.
/// 3. `NEAR_DUPLICATE`: title similarity in 0.84..0.96 or key numbers differ (non-transitive).
/// Missing values NEVER match each other!
pub fn detect_local_duplicates(
    run_id: &str,
    entries: &[(ParsedBibEntry, NormalizedEntryData)],
) -> (Vec<DuplicateGroupView>, usize) {
    let mut groups = Vec::new();

    // 1. Duplicate BibKeys
    let mut by_key: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, (pe, _)) in entries.iter().enumerate() {
        if !pe.bibkey.starts_with("__") {
            by_key.entry(pe.bibkey.clone()).or_default().push(idx);
        }
    }
    let mut dup_key_groups = 0usize;
    for (bkey, idxs) in &by_key {
        if idxs.len() >= 2 {
            dup_key_groups += 1;
            let members: Vec<DuplicateMemberView> = idxs
                .iter()
                .map(|&i| {
                    let (pe, nd) = &entries[i];
                    DuplicateMemberView {
                        entry_id: format!("{}:{}", run_id, pe.ordinal),
                        ordinal: pe.ordinal,
                        bibkey: pe.bibkey.clone(),
                        title: nd
                            .normalized_fields
                            .get("title")
                            .cloned()
                            .unwrap_or_else(|| "(无标题 / No title)".to_string()),
                        role: "KEY_COLLISION".to_string(),
                    }
                })
                .collect();
            groups.push(DuplicateGroupView {
                group_id: format!("{}:dupkey:{}", run_id, dup_key_groups),
                group_kind: DuplicateGroupKind::DuplicateBibkey,
                basis: format!("相同 BibKey `{}`（涉及 {} 条输入行）", bkey, idxs.len()),
                recommended_keep_entry_id: pick_most_complete_entry(run_id, entries, idxs),
                kept_entry_id: None,
                members,
                field_diffs: compute_group_field_diffs(entries, idxs),
                review_state: ReviewState::Pending,
            });
        }
    }

    // 2. Local Suspected Duplicates — Bucketed by strong ID, normalized title prefix, and first author surname (Sec 4.3)!
    let mut buckets: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, (pe, nd)) in entries.iter().enumerate() {
        if !pe.parse_ok {
            continue;
        }
        if let Some(d) = &nd.extracted_ids.doi {
            if !d.is_empty() {
                buckets.entry(format!("doi:{}", d)).or_default().push(idx);
            }
        }
        if let Some(ax) = &nd.extracted_ids.arxiv_id {
            if !ax.is_empty() {
                buckets
                    .entry(format!("ax:{}", ax.to_lowercase()))
                    .or_default()
                    .push(idx);
            }
        }
        if let Some(ac) = &nd.extracted_ids.acl_id {
            if !ac.is_empty() {
                buckets
                    .entry(format!("acl:{}", ac.to_lowercase()))
                    .or_default()
                    .push(idx);
            }
        }
        if let Some(t) = nd.normalized_fields.get("title") {
            let ct = canonical_title_for_match(t);
            // Bucket by first 2 non-numeric alphabetic words of title so ModelX 2 and ModelX 3 land in the same bucket,
            // while 500 distinct titles with different words or first authors only compare within small buckets!
            let alpha_words: Vec<&str> = ct
                .split_whitespace()
                .filter(|w| w.chars().any(|c| c.is_alphabetic()))
                .take(2)
                .collect();
            if !alpha_words.is_empty() {
                buckets
                    .entry(format!("tp:{}", alpha_words.join("_")))
                    .or_default()
                    .push(idx);
            }
            if let Some(fa) = nd.authors.first().filter(|a| !a.is_others) {
                let fam = normalize_name_token(&fa.family);
                if !fam.is_empty() && !alpha_words.is_empty() {
                    buckets
                        .entry(format!("fa:{}:{}", fam, alpha_words[0]))
                        .or_default()
                        .push(idx);
                }
            }
        }
    }

    let mut candidate_pairs = BTreeSet::new();
    for idxs in buckets.values() {
        if idxs.len() >= 2 && idxs.len() <= 80 {
            for a in 0..idxs.len() {
                for b in (a + 1)..idxs.len() {
                    let (i, j) = if idxs[a] < idxs[b] {
                        (idxs[a], idxs[b])
                    } else {
                        (idxs[b], idxs[a])
                    };
                    candidate_pairs.insert((i, j));
                }
            }
        }
    }

    let mut suspected_pairs: Vec<(usize, usize, String)> = Vec::new();
    let mut near_pairs: Vec<(usize, usize, String)> = Vec::new();

    for (i, j) in candidate_pairs {
            let (_, nd_i) = &entries[i];
            let (_, nd_j) = &entries[j];
            let title_i = nd_i.normalized_fields.get("title").map(|s| s.as_str()).unwrap_or("");
            let title_j = nd_j.normalized_fields.get("title").map(|s| s.as_str()).unwrap_or("");

            // Check non-empty strong ID match
            let same_doi = match (&nd_i.extracted_ids.doi, &nd_j.extracted_ids.doi) {
                (Some(a), Some(b)) if !a.is_empty() && a == b => Some(format!("相同规范 DOI `{}`", a)),
                _ => None,
            };
            let same_arxiv = match (&nd_i.extracted_ids.arxiv_id, &nd_j.extracted_ids.arxiv_id) {
                (Some(a), Some(b)) if !a.is_empty() && a.eq_ignore_ascii_case(b) => {
                    Some(format!("相同 arXiv ID `{}`", a))
                }
                _ => None,
            };
            let same_acl = match (&nd_i.extracted_ids.acl_id, &nd_j.extracted_ids.acl_id) {
                (Some(a), Some(b)) if !a.is_empty() && a.eq_ignore_ascii_case(b) => {
                    Some(format!("相同 ACL ID `{}`", a))
                }
                _ => None,
            };

            let t_sim = if !title_i.is_empty() && !title_j.is_empty() {
                title_similarity(title_i, title_j)
            } else {
                0.0
            };

            if let Some(id_basis) = same_doi.or(same_arxiv).or(same_acl) {
                // Sec 4.3: If ID is identical but titles conflict sharply, defer to identifier mismatch check!
                if !title_i.is_empty() && !title_j.is_empty() && t_sim < 0.55 {
                    near_pairs.push((
                        i,
                        j,
                        format!("{}，但题名明显冲突（相似度 {:.2}），需标识符错误核验", id_basis, t_sim),
                    ));
                } else {
                    suspected_pairs.push((i, j, id_basis));
                }
                continue;
            }

            if !title_i.is_empty() && !title_j.is_empty() {
                let nums_i = extract_title_numbers(title_i);
                let nums_j = extract_title_numbers(title_j);
                let auth_sim = if !nd_i.authors.is_empty() && !nd_j.authors.is_empty() {
                    author_sequence_f1(&nd_i.authors, &nd_j.authors)
                } else {
                    1.0
                };

                if are_locally_distinct_formal_works(nd_i, nd_j) {
                    continue;
                }

                if t_sim >= 0.96 && nums_i == nums_j && auth_sim >= 0.80 {
                    suspected_pairs.push((
                        i,
                        j,
                        format!("规范题名与作者高度重合（题名 {:.2}, 作者 {:.2}）", t_sim, auth_sim),
                    ));
                } else if t_sim >= 0.85 {
                    let reason = if nums_i != nums_j {
                        format!("题名接近但关键数字/版本号不同（{:?} vs {:?}）", nums_i, nums_j)
                    } else if auth_sim < 0.50 {
                        format!("题名接近（{:.2}）但作者序列差异显著", t_sim)
                    } else {
                        format!("近似题名条目（相似度 {:.2}）", t_sim)
                    };
                    near_pairs.push((i, j, reason));
                }
            }
        }

    // Group suspected duplicates cleanly via connected components
    if !suspected_pairs.is_empty() {
        let mut parent: Vec<usize> = (0..entries.len()).collect();
        fn find(p: &mut [usize], x: usize) -> usize {
            if p[x] != x {
                p[x] = find(p, p[x]);
            }
            p[x]
        }
        let mut reasons_by_pair: BTreeMap<(usize, usize), String> = BTreeMap::new();
        for (a, b, r) in suspected_pairs {
            let ra = find(&mut parent, a);
            let rb = find(&mut parent, b);
            if ra != rb {
                parent[rb] = ra;
            }
            reasons_by_pair.insert((a, b), r);
        }
        let mut comps: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for idx in 0..entries.len() {
            let r = find(&mut parent, idx);
            comps.entry(r).or_default().push(idx);
        }
        let mut sus_idx = 0usize;
        for (_, idxs) in comps {
            if idxs.len() >= 2 {
                sus_idx += 1;
                let basis = reasons_by_pair
                    .iter()
                    .find(|((a, _), _)| idxs.contains(a))
                    .map(|(_, r)| r.clone())
                    .unwrap_or_else(|| "本地字段与标题高度重合".to_string());
                let keep = pick_most_complete_entry(run_id, entries, &idxs);
                let members = idxs
                    .iter()
                    .map(|&i| {
                        let (pe, nd) = &entries[i];
                        let eid = format!("{}:{}", run_id, pe.ordinal);
                        DuplicateMemberView {
                            role: if Some(&eid) == keep.as_ref() {
                                "RECOMMENDED_KEEP".to_string()
                            } else {
                                "MEMBER".to_string()
                            },
                            entry_id: eid,
                            ordinal: pe.ordinal,
                            bibkey: pe.bibkey.clone(),
                            title: nd.normalized_fields.get("title").cloned().unwrap_or_default(),
                        }
                    })
                    .collect();
                groups.push(DuplicateGroupView {
                    group_id: format!("{}:localsus:{}", run_id, sus_idx),
                    group_kind: DuplicateGroupKind::LocalSuspected,
                    basis,
                    recommended_keep_entry_id: keep,
                    kept_entry_id: None,
                    members,
                    field_diffs: compute_group_field_diffs(entries, &idxs),
                    review_state: ReviewState::Pending,
                });
            }
        }
    }

    // Near duplicates are NEVER transitively chained (Sec 4.3: "不传递合并弱匹配")
    for (n_idx, (a, b, reason)) in near_pairs.into_iter().enumerate() {
        let pair_idxs = vec![a, b];
        let members = pair_idxs
            .iter()
            .map(|&i| {
                let (pe, nd) = &entries[i];
                DuplicateMemberView {
                    entry_id: format!("{}:{}", run_id, pe.ordinal),
                    ordinal: pe.ordinal,
                    bibkey: pe.bibkey.clone(),
                    title: nd.normalized_fields.get("title").cloned().unwrap_or_default(),
                    role: "NEAR_PAIR".to_string(),
                }
            })
            .collect();
        groups.push(DuplicateGroupView {
            group_id: format!("{}:near:{}", run_id, n_idx + 1),
            group_kind: DuplicateGroupKind::NearDuplicate,
            basis: reason,
            recommended_keep_entry_id: None,
            kept_entry_id: None,
            members,
            field_diffs: compute_group_field_diffs(entries, &pair_idxs),
            review_state: ReviewState::Pending,
        });
    }

    (groups, dup_key_groups)
}

fn are_locally_distinct_formal_works(
    a: &NormalizedEntryData,
    b: &NormalizedEntryData,
) -> bool {
    let both_formal_papers = matches!(
        a.resource_category,
        ResourceCategory::JournalPaper | ResourceCategory::ConferencePaper
    ) && matches!(
        b.resource_category,
        ResourceCategory::JournalPaper | ResourceCategory::ConferencePaper
    );
    if !both_formal_papers
        || a.extracted_ids.arxiv_id.is_some()
        || b.extracted_ids.arxiv_id.is_some()
    {
        return false;
    }
    let ya = a
        .normalized_fields
        .get("year")
        .and_then(|s| extract_four_digit_year(s))
        .and_then(|y| y.parse::<i32>().ok());
    let yb = b
        .normalized_fields
        .get("year")
        .and_then(|s| extract_four_digit_year(s))
        .and_then(|y| y.parse::<i32>().ok());
    let (Some(yi), Some(yj)) = (ya, yb) else {
        return false;
    };
    if (yi - yj).abs() < 2 {
        return false;
    }
    let va = a
        .normalized_fields
        .get("journal")
        .or_else(|| a.normalized_fields.get("booktitle"))
        .map(|s| s.trim())
        .unwrap_or("");
    let vb = b
        .normalized_fields
        .get("journal")
        .or_else(|| b.normalized_fields.get("booktitle"))
        .map(|s| s.trim())
        .unwrap_or("");
    !va.is_empty() && !vb.is_empty() && title_similarity(va, vb) < 0.55
}

fn pick_most_complete_entry(
    run_id: &str,
    entries: &[(ParsedBibEntry, NormalizedEntryData)],
    idxs: &[usize],
) -> Option<String> {
    idxs.iter()
        .max_by_key(|&&i| {
            let (pe, nd) = &entries[i];
            let has_doi = usize::from(nd.extracted_ids.doi.is_some()) * 4;
            let field_cnt = nd.normalized_fields.len();
            // Tie-break by earlier ordinal
            (has_doi + field_cnt, usize::MAX - pe.ordinal)
        })
        .map(|&i| format!("{}:{}", run_id, entries[i].0.ordinal))
}

fn compute_group_field_diffs(
    entries: &[(ParsedBibEntry, NormalizedEntryData)],
    idxs: &[usize],
) -> BTreeMap<String, Vec<String>> {
    let mut keys = BTreeSet::new();
    for &i in idxs {
        for k in entries[i].1.normalized_fields.keys() {
            keys.insert(k.clone());
        }
    }
    let mut diffs = BTreeMap::new();
    for k in keys {
        let vals: Vec<String> = idxs
            .iter()
            .map(|&i| {
                entries[i]
                    .1
                    .normalized_fields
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
