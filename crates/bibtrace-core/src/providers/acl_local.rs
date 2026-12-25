use crate::ingest::parse_bibtex_bytes;
use crate::models::{
    CandidateVersion, EvidenceRecord, LinkState, ProviderAttemptStatus, SourceRole,
};
use crate::normalize::{
    canonical_title_for_match, collapse_ws, normalize_doi_str, normalize_pages,
    parse_bibtex_authors, strip_latex, title_similarity,
};
use crate::providers::{infer_venue_track, ProviderCallOutcome};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use flate2::read::GzDecoder;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Read-only replaceable SQLite index for ACL Anthology (Sec 2.2, 2.3, 9.1).
/// Never blocks first startup; supports atomic temp-DB build + checksum verification + hot swap.
#[derive(Clone)]
pub struct AclLocalIndex {
    index_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct AclIndexMeta {
    pub version: String,
    pub synced_at: String,
    pub entry_count: usize,
    pub license: String,
    pub sha256: String,
}

impl AclLocalIndex {
    pub fn open_or_init_default() -> Result<Self> {
        let base = std::env::var("BIBTRACE_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("BibTrace")
            });
        let dir = base.join("indices");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("acl_anthology.sqlite3");
        let idx = Self { index_path: path };
        if !idx.index_path.exists() {
            idx.build_seed_snapshot()?;
        }
        Ok(idx)
    }

    pub fn at_path<P: AsRef<Path>>(path: P) -> Self {
        Self {
            index_path: path.as_ref().to_path_buf(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.index_path
    }

    pub fn metadata(&self) -> Option<AclIndexMeta> {
        if !self.index_path.exists() {
            return None;
        }
        let conn = Connection::open_with_flags(&self.index_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        let version: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| r.get(0))
            .ok()?;
        let synced_at: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'synced_at'", [], |r| r.get(0))
            .ok()?;
        let license: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'license'", [], |r| r.get(0))
            .unwrap_or_else(|_| "CC-BY-4.0 (ACL Anthology)".to_string());
        let sha256: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'sha256'", [], |r| r.get(0))
            .unwrap_or_default();
        let entry_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM acl_papers", [], |r| r.get(0))
            .unwrap_or(0);

        Some(AclIndexMeta {
            version,
            synced_at,
            entry_count: entry_count as usize,
            license,
            sha256,
        })
    }

    /// Atomically builds a new ACL SQLite snapshot from raw `.bib` or `.bib.gz` bytes into a temporary DB,
    /// verifies table integrity, and swaps it over `acl_anthology.sqlite3` (keeping old DB on failure, Sec 2.3).
    pub fn rebuild_from_bib_bytes(&self, raw_bytes: &[u8], version_tag: &str) -> Result<AclIndexMeta> {
        let bib_bytes: Vec<u8> = if raw_bytes.starts_with(&[0x1F, 0x8B]) {
            let mut decoder = GzDecoder::new(raw_bytes);
            let mut unzipped = Vec::new();
            decoder
                .read_to_end(&mut unzipped)
                .context("Failed to decompress anthology.bib.gz")?;
            unzipped
        } else {
            raw_bytes.to_vec()
        };

        let mut hasher = Sha256::new();
        hasher.update(&bib_bytes);
        let source_sha256 = hex::encode(hasher.finalize());

        let parsed = parse_bibtex_bytes(&bib_bytes, Some("UTF-8"))?;
        if parsed.entries.is_empty() {
            return Err(anyhow!("ACL Anthology input contained 0 valid BibTeX entries"));
        }

        if let Some(parent) = self.index_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = self.index_path.with_extension("tmp.sqlite3");
        if tmp_path.exists() {
            let _ = std::fs::remove_file(&tmp_path);
        }

        let mut conn = Connection::open(&tmp_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE acl_papers (
                 acl_id TEXT PRIMARY KEY,
                 doi TEXT,
                 title TEXT NOT NULL,
                 norm_title TEXT NOT NULL,
                 first_word TEXT NOT NULL,
                 authors_raw TEXT NOT NULL,
                 authors_json TEXT NOT NULL,
                 year INTEGER,
                 venue TEXT NOT NULL,
                 track TEXT NOT NULL,
                 volume TEXT,
                 pages TEXT,
                 publisher TEXT,
                 url TEXT NOT NULL
             );
             CREATE INDEX idx_acl_norm_title ON acl_papers(norm_title);
             CREATE INDEX idx_acl_first_word ON acl_papers(first_word);
             CREATE INDEX idx_acl_doi ON acl_papers(doi);",
        )?;

        let synced_at = Utc::now().to_rfc3339();
        let tx = conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO acl_papers
                 (acl_id, doi, title, norm_title, first_word, authors_raw, authors_json, year, venue, track, volume, pages, publisher, url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;

            for e in &parsed.entries {
                if !e.parse_ok {
                    continue;
                }
                let Some(raw_title) = e.raw_fields.get("title") else {
                    continue;
                };
                let title = collapse_ws(&strip_latex(raw_title));
                let norm_title = canonical_title_for_match(&title);
                if norm_title.is_empty() {
                    continue;
                }
                let first_word = norm_title
                    .split_whitespace()
                    .find(|w| w.len() >= 3)
                    .unwrap_or_else(|| norm_title.split_whitespace().next().unwrap_or(""))
                    .to_string();

                let url = e
                    .raw_fields
                    .get("url")
                    .map(|u| u.trim().to_string())
                    .unwrap_or_else(|| format!("https://aclanthology.org/{}/", e.bibkey));

                let acl_id = extract_acl_id_from_url_or_key(&url, &e.bibkey);
                let doi = e
                    .raw_fields
                    .get("doi")
                    .and_then(|d| normalize_doi_str(d));
                let authors_raw = e
                    .raw_fields
                    .get("author")
                    .or_else(|| e.raw_fields.get("editor"))
                    .cloned()
                    .unwrap_or_default();
                let authors = parse_bibtex_authors(&authors_raw);
                let year = e
                    .raw_fields
                    .get("year")
                    .and_then(|y| y.trim().parse::<i32>().ok());
                let venue = e
                    .raw_fields
                    .get("booktitle")
                    .or_else(|| e.raw_fields.get("journal"))
                    .map(|v| collapse_ws(&strip_latex(v)))
                    .unwrap_or_else(|| "ACL Anthology".to_string());
                let track = infer_venue_track(&venue, doi.as_deref(), Some(&acl_id))
                    .unwrap_or_else(|| "Main".to_string());
                let volume = e.raw_fields.get("volume").map(|v| collapse_ws(&strip_latex(v)));
                let pages = e.raw_fields.get("pages").map(|p| normalize_pages(p));
                let publisher = e
                    .raw_fields
                    .get("publisher")
                    .map(|p| collapse_ws(&strip_latex(p)));

                stmt.execute(params![
                    acl_id,
                    doi,
                    title,
                    norm_title,
                    first_word,
                    collapse_ws(&strip_latex(&authors_raw)),
                    serde_json::to_string(&authors)?,
                    year,
                    venue,
                    track,
                    volume,
                    pages,
                    publisher,
                    url,
                ])?;
                inserted += 1;
            }
        }
        if inserted == 0 {
            return Err(anyhow!("ACL index build produced 0 paper records; aborting swap"));
        }

        tx.execute(
            "INSERT INTO meta (key, value) VALUES
             ('version', ?1), ('synced_at', ?2), ('license', 'CC-BY-4.0 (ACL Anthology)'), ('sha256', ?3)",
            params![version_tag, synced_at, source_sha256],
        )?;
        tx.commit()?;
        drop(conn);

        // Verify read-only open before atomic replacement
        let verify_conn = Connection::open_with_flags(&tmp_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let count_check: i64 = verify_conn.query_row("SELECT COUNT(*) FROM acl_papers", [], |r| r.get(0))?;
        drop(verify_conn);
        if count_check <= 0 {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(anyhow!("Temporary ACL index failed post-build verification"));
        }

        std::fs::rename(&tmp_path, &self.index_path)?;

        Ok(AclIndexMeta {
            version: version_tag.to_string(),
            synced_at,
            entry_count: count_check as usize,
            license: "CC-BY-4.0 (ACL Anthology)".to_string(),
            sha256: source_sha256,
        })
    }

    /// Initializes a curated built-in CC-BY-4.0 ACL Anthology seed snapshot so fresh installs work offline immediately.
    pub fn build_seed_snapshot(&self) -> Result<AclIndexMeta> {
        const SEED_ACL_BIB: &str = r#"
@inproceedings{devlin-etal-2019-bert,
    title = "{BERT}: Pre-training of Deep Bidirectional Transformers for Language Understanding",
    author = "Devlin, Jacob  and Chang, Ming-Wei  and Lee, Kenton  and Toutanova, Kristina",
    booktitle = "Proceedings of the 2019 Conference of the North {A}merican Chapter of the Association for Computational Linguistics: Human Language Technologies, Volume 1 (Long and Short Papers)",
    year = "2019",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/N19-1423/",
    doi = "10.18653/v1/N19-1423",
    pages = "4171--4186"
}
@inproceedings{zang-etal-2020-multiwoz,
    title = "{M}ulti{WOZ} 2.2 : A Dialogue Dataset with Additional Annotation Corrections and State Tracking Baselines",
    author = "Zang, Xiaoxue  and Rastogi, Abhinav  and Srinivas, Sunkara  and Gupta, Raghav  and Zhang, Jianguo  and Chen, Jindong",
    booktitle = "Proceedings of the 2nd Workshop on Natural Language Processing for Conversational AI",
    year = "2020",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2020.nlp4convai-1.13/",
    doi = "10.18653/v1/2020.nlp4convai-1.13",
    pages = "109--117"
}
@inproceedings{budzianowski-etal-2018-multiwoz,
    title = "{M}ulti{WOZ} - A Large-Scale Multi-Domain {W}izard-of-{O}z Dataset for Task-Oriented Dialogue Modelling",
    author = "Budzianowski, Pawe{\l}  and Wen, Tsung-Hsien  and Tseng, Bo-Hsiang  and Casanueva, I{\~n}igo  and Ultes, Stefan  and Ramadan, Osman  and Ga{\v{s}}i{\'c}, Milica",
    booktitle = "Proceedings of the 2018 Conference on Empirical Methods in Natural Language Processing",
    year = "2018",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/D18-1547/",
    doi = "10.18653/v1/D18-1547",
    pages = "5016--5026"
}
@inproceedings{lewis-etal-2020-bart,
    title = "{BART}: Denoising Sequence-to-Sequence Pre-training for Natural Language Generation, Translation, and Comprehension",
    author = "Lewis, Mike  and Liu, Yinhan  and Goyal, Naman  and Ghazvininejad, Marjan  and Mohamed, Abdelrahman  and Levy, Omer  and Stoyanov, Veselin  and Zettlemoyer, Luke",
    booktitle = "Proceedings of the 58th Annual Meeting of the Association for Computational Linguistics",
    year = "2020",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2020.acl-main.703/",
    doi = "10.18653/v1/2020.acl-main.703",
    pages = "7871--7880"
}
@inproceedings{conneau-etal-2020-unsupervised,
    title = "Unsupervised Cross-lingual Representation Learning at Scale",
    author = "Conneau, Alexis  and Khandelwal, Kartikay  and Goyal, Naman  and Chaudhary, Vishrav  and Wenzek, Guillaume  and Guzm{\'a}n, Francisco  and Grave, Edouard  and Ott, Myle  and Zettlemoyer, Luke  and Stoyanov, Veselin",
    booktitle = "Proceedings of the 58th Annual Meeting of the Association for Computational Linguistics",
    year = "2020",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2020.acl-main.747/",
    doi = "10.18653/v1/2020.acl-main.747",
    pages = "8440--8451"
}
@inproceedings{lin-etal-2022-truthfulqa,
    title = "{T}ruthful{QA}: Measuring How Models Mimic Human Falsehoods",
    author = "Lin, Stephanie  and Hilton, Jacob  and Evans, Owain",
    booktitle = "Proceedings of the 60th Annual Meeting of the Association for Computational Linguistics (Volume 1: Long Papers)",
    year = "2022",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2022.acl-long.229/",
    doi = "10.18653/v1/2022.acl-long.229",
    pages = "3214--3252"
}
@inproceedings{min-etal-2023-factscore,
    title = "{FA}ct{S}core: Fine-grained Atomic Evaluation of Factual Precision in Long Form Text Generation",
    author = "Min, Sewon  and Krishna, Kalpesh  and Lyu, Xinxi  and Lewis, Mike  and Yih, Wen-tau  and Koh, Pang Wei  and Iyyer, Mohit  and Zettlemoyer, Luke  and Hajishirzi, Hannaneh",
    booktitle = "Proceedings of the 2023 Conference on Empirical Methods in Natural Language Processing",
    year = "2023",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2023.emnlp-main.741/",
    doi = "10.18653/v1/2023.emnlp-main.741",
    pages = "12076--12100"
}
@inproceedings{jiang-etal-2023-active,
    title = "Active Retrieval Augmented Generation",
    author = "Jiang, Zhengbao  and Xu, Frank  and Gao, Luyu  and Sun, Zhiqing  and Liu, Qian  and Dwivedi-Yu, Jane  and Yang, Yiming  and Callan, Jamie  and Neubig, Graham",
    booktitle = "Proceedings of the 2023 Conference on Empirical Methods in Natural Language Processing",
    year = "2023",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2023.emnlp-main.495/",
    doi = "10.18653/v1/2023.emnlp-main.495",
    pages = "7969--7992"
}
@inproceedings{sun-etal-2023-chatgpt,
    title = "Is {C}hat{GPT} Good at Search? Investigating Large Language Models as Re-Ranking Agents",
    author = "Sun, Weiwei  and Yan, Lingyong  and Ma, Xinyu  and Wang, Shuaiqiang  and Ren, Pengjie  and Chen, Zhumin  and Yin, Dawei  and Ren, Zhaochun",
    booktitle = "Proceedings of the 2023 Conference on Empirical Methods in Natural Language Processing",
    year = "2023",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2023.emnlp-main.923/",
    doi = "10.18653/v1/2023.emnlp-main.923",
    pages = "14918--14937"
}
@inproceedings{zhang-etal-2023-extractive,
    title = "Extractive Summarization via ChatGPT for Faithful Summary Generation",
    author = "Zhang, Haopeng  and Liu, Xiao  and Zhang, Jiawei",
    booktitle = "Findings of the Association for Computational Linguistics: EMNLP 2023",
    year = "2023",
    publisher = "Association for Computational Linguistics",
    url = "https://aclanthology.org/2023.findings-emnlp.214/",
    doi = "10.18653/v1/2023.findings-emnlp.214",
    pages = "3270--3278"
}
"#;
        self.rebuild_from_bib_bytes(SEED_ACL_BIB.as_bytes(), "2026.12-seed")
    }

    pub fn lookup_id(&self, entry_id: &str, id_or_doi: &str) -> ProviderCallOutcome {
        let started = Instant::now();
        if !self.index_path.exists() {
            return ProviderCallOutcome::skipped(
                "acl_local",
                "lookup_id",
                id_or_doi,
                ProviderAttemptStatus::Disabled,
                "ACL 本地索引不可用 / ACL local index unavailable",
            );
        }
        let Ok(conn) = Connection::open_with_flags(&self.index_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return ProviderCallOutcome::skipped(
                "acl_local",
                "lookup_id",
                id_or_doi,
                ProviderAttemptStatus::InvalidResponse,
                "Failed to open ACL local SQLite index",
            );
        };

        let clean = id_or_doi
            .trim()
            .trim_start_matches("https://aclanthology.org/")
            .trim_start_matches("https://doi.org/")
            .trim_start_matches("10.18653/v1/")
            .trim_end_matches('/');

        let doi_query = format!("10.18653/v1/{}", clean.to_lowercase());
        let row = conn
            .query_row(
                "SELECT acl_id, doi, title, norm_title, authors_raw, authors_json, year, venue, track, volume, pages, publisher, url
                 FROM acl_papers
                 WHERE LOWER(acl_id) = LOWER(?1) OR LOWER(doi) = LOWER(?2) OR LOWER(doi) = LOWER(?1)
                 LIMIT 1",
                params![clean, doi_query],
                Self::map_acl_row,
            )
            .optional();

        match row {
            Ok(Some(rec)) => {
                let (cand, ev) = Self::to_candidate_and_evidence(entry_id, rec, "ID_PATH");
                ProviderCallOutcome {
                    provider: "acl_local".to_string(),
                    operation: "lookup_id".to_string(),
                    sanitized_query: id_or_doi.to_string(),
                    status: ProviderAttemptStatus::Ok,
                    http_status: None,
                    candidates: vec![cand],
                    evidence: vec![ev],
                    from_cache: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_detail: None,
                }
            }
            Ok(None) => ProviderCallOutcome {
                provider: "acl_local".to_string(),
                operation: "lookup_id".to_string(),
                sanitized_query: id_or_doi.to_string(),
                status: ProviderAttemptStatus::NoMatch,
                http_status: None,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: None,
            },
            Err(e) => ProviderCallOutcome::skipped(
                "acl_local",
                "lookup_id",
                id_or_doi,
                ProviderAttemptStatus::InvalidResponse,
                &e.to_string(),
            ),
        }
    }

    pub fn search_title(&self, entry_id: &str, query_title: &str, match_track: &str) -> ProviderCallOutcome {
        let started = Instant::now();
        if !self.index_path.exists() {
            return ProviderCallOutcome::skipped(
                "acl_local",
                "search_title",
                query_title,
                ProviderAttemptStatus::Disabled,
                "ACL 本地索引不可用 / ACL local index unavailable",
            );
        }
        let Ok(conn) = Connection::open_with_flags(&self.index_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return ProviderCallOutcome::skipped(
                "acl_local",
                "search_title",
                query_title,
                ProviderAttemptStatus::InvalidResponse,
                "Failed to open ACL local SQLite index",
            );
        };

        let norm = canonical_title_for_match(query_title);
        if norm.is_empty() {
            return ProviderCallOutcome {
                provider: "acl_local".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: query_title.to_string(),
                status: ProviderAttemptStatus::NoMatch,
                http_status: None,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: None,
            };
        }

        let first_word = norm
            .split_whitespace()
            .find(|w| w.len() >= 3)
            .unwrap_or_else(|| norm.split_whitespace().next().unwrap_or(""))
            .to_string();
        let like_pattern = format!("%{}%", first_word);

        let mut stmt = match conn.prepare(
            "SELECT acl_id, doi, title, norm_title, authors_raw, authors_json, year, venue, track, volume, pages, publisher, url
             FROM acl_papers
             WHERE norm_title = ?1 OR first_word = ?2 OR norm_title LIKE ?3
             LIMIT 100",
        ) {
            Ok(s) => s,
            Err(e) => {
                return ProviderCallOutcome::skipped(
                    "acl_local",
                    "search_title",
                    query_title,
                    ProviderAttemptStatus::InvalidResponse,
                    &e.to_string(),
                )
            }
        };

        let rows: Vec<AclRow> = stmt
            .query_map(params![norm, first_word, like_pattern], Self::map_acl_row)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|r| r.ok())
            .collect();

        let mut scored: Vec<(f64, AclRow)> = rows
            .into_iter()
            .map(|r| (title_similarity(query_title, &r.title), r))
            .filter(|(sim, _)| *sim >= 0.55)
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(5);

        if scored.is_empty() {
            return ProviderCallOutcome {
                provider: "acl_local".to_string(),
                operation: "search_title".to_string(),
                sanitized_query: query_title.to_string(),
                status: ProviderAttemptStatus::NoMatch,
                http_status: None,
                candidates: Vec::new(),
                evidence: Vec::new(),
                from_cache: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_detail: None,
            };
        }

        let mut candidates = Vec::new();
        let mut evidence = Vec::new();
        for (_, row) in scored {
            let (cand, ev) = Self::to_candidate_and_evidence(entry_id, row, match_track);
            candidates.push(cand);
            evidence.push(ev);
        }

        ProviderCallOutcome {
            provider: "acl_local".to_string(),
            operation: "search_title".to_string(),
            sanitized_query: query_title.to_string(),
            status: ProviderAttemptStatus::Ok,
            http_status: None,
            candidates,
            evidence,
            from_cache: false,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error_detail: None,
        }
    }

    fn map_acl_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AclRow> {
        Ok(AclRow {
            acl_id: r.get(0)?,
            doi: r.get(1)?,
            title: r.get(2)?,
            norm_title: r.get(3)?,
            authors_raw: r.get(4)?,
            authors_json: r.get(5)?,
            year: r.get(6)?,
            venue: r.get(7)?,
            track: r.get(8)?,
            volume: r.get(9)?,
            pages: r.get(10)?,
            publisher: r.get(11)?,
            url: r.get(12)?,
        })
    }

    fn to_candidate_and_evidence(
        entry_id: &str,
        row: AclRow,
        match_track: &str,
    ) -> (CandidateVersion, EvidenceRecord) {
        let ev_id = format!("ev:{}:acl:{}", entry_id, row.acl_id);
        let authors = serde_json::from_str(&row.authors_json).unwrap_or_default();
        let mut obs = BTreeMap::new();
        obs.insert("title".to_string(), row.title.clone());
        obs.insert("author".to_string(), row.authors_raw.clone());
        obs.insert("booktitle".to_string(), row.venue.clone());
        obs.insert("track".to_string(), row.track.clone());
        if let Some(y) = row.year {
            obs.insert("year".to_string(), y.to_string());
        }
        if let Some(p) = &row.pages {
            obs.insert("pages".to_string(), p.clone());
        }
        if let Some(d) = &row.doi {
            obs.insert("doi".to_string(), d.clone());
        }
        if let Some(pub_name) = &row.publisher {
            obs.insert("publisher".to_string(), pub_name.clone());
        }

        let mut hasher = Sha256::new();
        hasher.update(serde_json::to_string(&obs).unwrap_or_default().as_bytes());
        let snapshot_hash = hex::encode(&hasher.finalize()[..8]);

        let ev = EvidenceRecord {
            evidence_id: ev_id.clone(),
            provider: "acl".to_string(),
            source_role: SourceRole::Direct,
            record_id: row.acl_id.clone(),
            record_url: Some(row.url.clone()),
            url_label: "PAPER_PAGE".to_string(),
            retrieved_at: Utc::now().to_rfc3339(),
            link_state: LinkState::IdDerived,
            observed_fields: obs,
            origin_upstream: Some("acl_anthology".to_string()),
            snapshot_hash,
            from_cache: false,
        };

        let ver_type = if row.track == "Journal" {
            "JOURNAL_FORMAL"
        } else if row.track == "Workshop" {
            "WORKSHOP"
        } else {
            "CONFERENCE_FORMAL"
        };

        let label = format!(
            "ACL Anthology {} ({}{})",
            row.year.map(|y| y.to_string()).unwrap_or_default(),
            row.acl_id,
            if row.track != "Main" {
                format!(" · {}", row.track)
            } else {
                String::new()
            }
        );

        let cand = CandidateVersion {
            version_id: format!("acl:{}", row.acl_id),
            work_id: None,
            version_type: ver_type.to_string(),
            label,
            title: row.title,
            normalized_title: row.norm_title,
            authors,
            year: row.year,
            alt_years: Vec::new(),
            date_type: Some("print".to_string()),
            date_raw: row.year.map(|y| y.to_string()),
            date_precision: "year".to_string(),
            venue: Some(row.venue),
            track: Some(row.track),
            volume: row.volume,
            number: None,
            pages: row.pages,
            article_number: None,
            publisher: row.publisher.clone(),
            alt_publishers: row.publisher.into_iter().collect(),
            isbn: None,
            editors: Vec::new(),
            doi: row.doi,
            arxiv_id: None,
            arxiv_version: None,
            acl_id: Some(row.acl_id),
            dblp_key: None,
            openreview_id: None,
            journal_ref: None,
            canonical_url: Some(row.url),
            score: 0.0,
            match_track: match_track.to_string(),
            source_role: SourceRole::Direct,
            evidence_ids: vec![ev_id],
        };

        (cand, ev)
    }
}

struct AclRow {
    acl_id: String,
    doi: Option<String>,
    title: String,
    norm_title: String,
    authors_raw: String,
    authors_json: String,
    year: Option<i32>,
    venue: String,
    track: String,
    volume: Option<String>,
    pages: Option<String>,
    publisher: Option<String>,
    url: String,
}

fn extract_acl_id_from_url_or_key(url: &str, fallback_key: &str) -> String {
    if let Some(idx) = url.find("aclanthology.org/") {
        let rest = &url[idx + "aclanthology.org/".len()..];
        let id = rest.trim_matches('/').trim_end_matches(".pdf");
        if !id.is_empty() {
            return id.to_string();
        }
    }
    fallback_key.to_string()
}
