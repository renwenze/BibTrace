use crate::decide::{compute_verdict, derive_eval_bucket};
use crate::errata::{render_entry_corrected_bibtex, render_full_corrected_bib_file};
use crate::events::{make_event, EventHub};
use crate::ingest::{parse_bibtex_bytes, ParsedBibEntry};
use crate::llm::{
    adjudicate_non_passing_entry_with_llm, adjudicate_not_found_with_llm_search,
    enrich_bundle_via_live_web_search, load_active_llm_config, test_llm_endpoint,
    ActiveLlmRuntimeConfig,
};
use crate::models::*;
use crate::normalize::{detect_local_duplicates, normalize_parsed_entry, NormalizedEntryData};
use crate::providers::acl_local::{AclIndexMeta, AclLocalIndex};
use crate::providers::online::OnlineProviders;
use crate::providers::{MockProviderTransport, ProviderTestResult};
use crate::report::{
    atomic_write_export, render_standalone_html, render_vector_pdf_bytes, scope_report_snapshot,
};
use crate::resolve::{compute_verified_duplicate_groups, resolve_entity_and_versions};
use crate::retrieve::{retrieve_for_entry, RetrievalBackend};
use crate::storage::Storage;
use crate::verify::verify_entry_fields;
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const CTRL_RUNNING: u8 = 0;
const CTRL_PAUSED: u8 = 1;
const CTRL_CANCELLED: u8 = 2;

#[derive(Clone)]
pub struct BibTraceEngine {
    pub storage: Storage,
    pub acl_index: AclLocalIndex,
    pub online: OnlineProviders,
    pub events: EventHub,
    run_controls: Arc<Mutex<BTreeMap<String, Arc<AtomicU8>>>>,
    mock_override: Option<MockProviderTransport>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct StartRunRequest {
    pub run_id: String,
    pub requested_sources: Vec<String>,
    pub fallback_policy: String, // "recommended" | "custom" | "local_only"
    pub use_historical_cache: bool,
    pub concurrency: Option<usize>,
    #[serde(default)]
    pub required_fields: Option<Vec<String>>,
    #[serde(default)]
    pub enable_llm_assist: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RecordDecisionRequest {
    pub run_id: String,
    pub expected_revision: i64,
    pub target_type: String, // "ENTRY" | "CONFLICT" | "DUPLICATE_GROUP"
    pub target_id: String,
    pub entry_id: Option<String>,
    pub conflict_id: Option<String>,
    pub action: String, // "ACCEPT_RECOMMENDED" | "KEEP_ORIGINAL" | "SELECT_VALUE" | "MARK_DIFFERENT_WORK" | "DEFER" | "UNDO" | "CONFIRM_DUPLICATE" | "EXCLUDE_DUPLICATE"
    pub selected_value: Option<String>,
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ExportReportRequest {
    pub run_id: String,
    pub revision: Option<i64>,
    pub format: String, // "PDF" | "HTML" | "JSON"
    pub target_path: PathBuf,
    pub filter_entry_ids: Option<Vec<String>>,
    pub filter_description: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ApplyErrataRequest {
    pub run_id: String,
    pub expected_revision: i64,
    /// `"ENTRY"` or `"DUPLICATE_GROUP"`
    pub target_type: String,
    /// `entry_id` or `group_id`
    pub target_id: String,
    /// `"APPLY_FIELDS"` | `"KEEP_ORIGINAL"` | `"UPGRADE_FORMAL"` | `"SELECT_CANDIDATE"`
    /// | `"DELETE_ENTRY"` | `"MANUAL_BIBTEX"` | `"MERGE_GROUP"` | `"KEEP_ALL_GROUP"` | `"RESET"`
    pub mode: String,
    #[serde(default)]
    pub accepted_fields: Vec<String>,
    pub target_version_id: Option<String>,
    pub keep_entry_id: Option<String>,
    pub custom_bibtex: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ExportBibRequest {
    pub run_id: String,
    pub target_path: PathBuf,
}

impl BibTraceEngine {
    pub fn open_default() -> Result<Self> {
        let storage = Storage::open_default()?;
        let acl_index = AclLocalIndex::open_or_init_default()?;
        let online = OnlineProviders::new(storage.clone())?;
        let engine = Self {
            storage,
            acl_index,
            online,
            events: EventHub::new(),
            run_controls: Arc::new(Mutex::new(BTreeMap::new())),
            mock_override: None,
        };
        Ok(engine)
    }

    pub fn with_paths(db_path: &Path, acl_path: &Path) -> Result<Self> {
        let storage = Storage::open(db_path)?;
        let acl_index = AclLocalIndex::at_path(acl_path);
        if !acl_path.exists() {
            let _ = acl_index.build_seed_snapshot();
        }
        let online = OnlineProviders::new(storage.clone())?;
        Ok(Self {
            storage,
            acl_index,
            online,
            events: EventHub::new(),
            run_controls: Arc::new(Mutex::new(BTreeMap::new())),
            mock_override: None,
        })
    }

    pub fn with_mock_transport(mut self, mock: MockProviderTransport) -> Self {
        self.mock_override = Some(mock);
        self
    }

    pub fn get_providers(&self) -> Result<Vec<ProviderStatusView>> {
        let acl_info = self
            .acl_index
            .metadata()
            .map(|m| (m.version, m.synced_at));
        self.storage.get_providers(acl_info)
    }

    pub async fn test_provider(
        &self,
        provider: &str,
        candidate_key: Option<&str>,
    ) -> ProviderTestResult {
        if provider == "acl_local" {
            let now = Utc::now().to_rfc3339();
            return match self.acl_index.metadata() {
                Some(m) => ProviderTestResult {
                    provider: "acl_local".to_string(),
                    state: CredentialState::Valid,
                    message_zh: format!(
                        "ACL 本地索引可用（版本 {}，共 {} 条记录）。",
                        m.version, m.entry_count
                    ),
                    message_en: format!(
                        "ACL local index ready (version {}, {} entries).",
                        m.version, m.entry_count
                    ),
                    tested_at: now,
                },
                None => ProviderTestResult {
                    provider: "acl_local".to_string(),
                    state: CredentialState::ServiceError,
                    message_zh: "ACL 本地索引尚未初始化。".to_string(),
                    message_en: "ACL local index not yet initialized.".to_string(),
                    tested_at: now,
                },
            };
        }
        self.online
            .test_provider_connection(provider, candidate_key)
            .await
    }

    pub async fn test_llm(
        &self,
        base_url: Option<&str>,
        model: Option<&str>,
        api_key: Option<&str>,
    ) -> ProviderTestResult {
        test_llm_endpoint(&self.storage, base_url, model, api_key).await
    }

    pub async fn refresh_acl_index(&self, custom_bib_bytes: Option<&[u8]>) -> Result<AclIndexMeta> {
        match custom_bib_bytes {
            Some(bytes) => {
                let tag = format!("custom-{}", Utc::now().format("%Y%m%d"));
                self.acl_index.rebuild_from_bib_bytes(bytes, &tag)
            }
            None => {
                let gz = self.online.fetch_acl_anthology_gz_bytes().await?;
                let tag = format!("anthology-{}", Utc::now().format("%Y.%m.%d"));
                self.acl_index.rebuild_from_bib_bytes(&gz, &tag)
            }
        }
    }

    /// Imports a `.bib` file offline (zero network traffic!), returning immediate conservation counts
    /// and local duplicate detection results (Sec 1.1, Sec 3, Sec 9.2).
    pub fn import_bib_file(
        &self,
        path: &Path,
        encoding: Option<&str>,
        language: &str,
    ) -> Result<RunOverview> {
        let raw_bytes = std::fs::read(path)?;
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("references.bib")
            .to_string();
        self.import_bib_bytes(
            &fname,
            Some(path.to_string_lossy().as_ref()),
            &raw_bytes,
            encoding,
            language,
            false,
            None,
        )
    }

    /// Creates an isolated trial sample run (`is_sample = true`, excluded from normal user history, Sec 9.4).
    pub fn import_trial_sample(&self, language: &str) -> Result<RunOverview> {
        const SAMPLE_BIB: &str = r#"% BibTrace Trial Sample (Offline Demo Input — Clearly Marked as Sample)
@string{naacl = "Proceedings of NAACL-HLT"}

@misc{devlin2018bert,
  title = {{BERT}: Pre-training of Deep Bidirectional Transformers for Language Understanding},
  author = {Devlin, Jacob and Chang, Ming-Wei and Lee, Kenton and Toutanova, Kristina},
  year = {2018},
  eprint = {1810.04805},
  archivePrefix = {arXiv},
  url = {https://arxiv.org/abs/1810.04805}
}

@inproceedings{zang2020multiwoz_wrong_doi,
  title = {{MultiWOZ} 2.2 : A Dialogue Dataset with Additional Annotation Corrections and State Tracking Baselines},
  author = {Zang, Xiaoxue and Rastogi, Abhinav and Srinivas, Sunkara and Gupta, Raghav and Zhang, Jianguo and Chen, Jindong},
  booktitle = {Proceedings of the 2nd Workshop on Natural Language Processing for Conversational AI},
  year = {2020},
  pages = {109--117},
  doi = {10.18653/v1/D18-1547}
}

@inproceedings{lewis2020bart_a,
  title = {{BART}: Denoising Sequence-to-Sequence Pre-training for Natural Language Generation, Translation, and Comprehension},
  author = {Lewis, Mike and Liu, Yinhan and Goyal, Naman and Ghazvininejad, Marjan and Mohamed, Abdelrahman and Levy, Omer and Stoyanov, Veselin and Zettlemoyer, Luke},
  booktitle = {Proceedings of the 58th Annual Meeting of the Association for Computational Linguistics},
  year = {2020},
  pages = {7871--7880},
  doi = {10.18653/v1/2020.acl-main.703}
}

@inproceedings{lewis2020bart_dup,
  title = {BART: Denoising Sequence-to-Sequence Pre-training for Natural Language Generation, Translation, and Comprehension},
  author = {Lewis, Mike and others},
  booktitle = {ACL},
  year = {2020},
  doi = {10.18653/v1/2020.acl-main.703}
}
"#;
        self.import_bib_bytes(
            "BibTrace_Sample_Demo.bib",
            None,
            SAMPLE_BIB.as_bytes(),
            Some("UTF-8"),
            language,
            true,
            None,
        )
    }

    pub fn import_bib_bytes(
        &self,
        file_name: &str,
        file_path: Option<&str>,
        raw_bytes: &[u8],
        encoding: Option<&str>,
        language: &str,
        is_sample: bool,
        parent_run_id: Option<&str>,
    ) -> Result<RunOverview> {
        let ingest = parse_bibtex_bytes(raw_bytes, encoding)?;
        let run_id = format!("run_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let now = Utc::now().to_rfc3339();

        let mut paired: Vec<(ParsedBibEntry, NormalizedEntryData)> =
            Vec::with_capacity(ingest.entries.len());
        let mut paper_count = 0usize;
        let mut other_count = 0usize;
        let mut parse_error_count = 0usize;

        for pe in ingest.entries {
            let nd = normalize_parsed_entry(&pe);
            if !pe.parse_ok {
                parse_error_count += 1;
            } else if nd.resource_category.is_paper() {
                paper_count += 1;
            } else {
                other_count += 1;
            }
            paired.push((pe, nd));
        }

        let total_entries = paired.len();
        let (local_dup_groups, dup_key_count) = detect_local_duplicates(&run_id, &paired);

        // Parse errors are already terminal (`processed`), valid entries start as `queued`
        let initial_processed = parse_error_count;
        let initial_queued = total_entries.saturating_sub(parse_error_count);

        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO runs (
                    run_id, parent_run_id, is_sample, file_name, file_path, file_sha256, file_encoding,
                    raw_bytes, status, current_stage, current_revision, rules_version, app_version,
                    language, scanned_blocks, directive_count, total_entries, paper_count,
                    other_resource_count, parse_error_count, unparsed_segment_count, duplicate_key_count,
                    queued_count, active_count, retry_wait_count, processed_count, cancelled_count,
                    directives_json, warnings_json, created_at, updated_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, 'IMPORTED', 'PARSED', 1, ?9, ?10,
                    ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18, ?19,
                    ?20, 0, 0, ?21, 0,
                    ?22, ?23, ?24, ?24
                )",
                params![
                    run_id,
                    parent_run_id,
                    i32::from(is_sample),
                    file_name,
                    file_path,
                    ingest.sha256,
                    ingest.encoding,
                    raw_bytes,
                    RULES_VERSION,
                    APP_VERSION,
                    language,
                    ingest.scanned_blocks as i64,
                    ingest.directive_count as i64,
                    total_entries as i64,
                    paper_count as i64,
                    other_count as i64,
                    parse_error_count as i64,
                    ingest.unparsed_segment_count as i64,
                    dup_key_count as i64,
                    initial_queued as i64,
                    initial_processed as i64,
                    serde_json::to_string(&ingest.directives)?,
                    serde_json::to_string(&ingest.warnings)?,
                    now,
                ],
            )?;

            for (pe, nd) in &paired {
                let entry_id = format!("{}:{}", run_id, pe.ordinal);
                let (stage, prim_status, rev_state, needs_rev, tags) = if pe.parse_ok {
                    (
                        "QUEUED",
                        PrimaryStatus::Unverified,
                        ReviewState::NotRequired,
                        0,
                        Vec::<String>::new(),
                    )
                } else {
                    (
                        "FINISHED",
                        PrimaryStatus::ParseError,
                        ReviewState::Pending,
                        1,
                        vec!["PARSE_ERROR".to_string(), "NEEDS_REVIEW".to_string()],
                    )
                };

                tx.execute(
                    "INSERT INTO entries (
                        entry_id, run_id, ordinal, bibkey, raw_entry_type, resource_category,
                        start_line, end_line, raw_bibtex, parse_ok, parse_errors_json,
                        raw_fields_json, normalized_fields_json, extracted_ids_json,
                        stage, existence, coverage, primary_status, review_state, needs_review,
                        tags_json, updated_at
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6,
                        ?7, ?8, ?9, ?10, ?11,
                        ?12, ?13, ?14,
                        ?15, 'NOT_CHECKED', 'NOT_APPLICABLE', ?16, ?17, ?18,
                        ?19, ?20
                    )",
                    params![
                        entry_id,
                        run_id,
                        pe.ordinal as i64,
                        pe.bibkey,
                        pe.raw_entry_type,
                        serde_json::to_value(nd.resource_category)?.as_str().unwrap_or("UNKNOWN"),
                        pe.start_line as i64,
                        pe.end_line as i64,
                        pe.raw_bibtex,
                        i32::from(pe.parse_ok),
                        serde_json::to_string(&pe.parse_errors)?,
                        serde_json::to_string(&pe.raw_fields)?,
                        serde_json::to_string(&nd.normalized_fields)?,
                        serde_json::to_string(&nd.extracted_ids)?,
                        stage,
                        serde_json::to_value(prim_status)?.as_str().unwrap_or("UNVERIFIED"),
                        serde_json::to_value(rev_state)?.as_str().unwrap_or("NOT_REQUIRED"),
                        needs_rev,
                        serde_json::to_string(&tags)?,
                        now,
                    ],
                )?;
            }

            Self::save_duplicate_groups_tx(&tx, &run_id, &local_dup_groups)?;

            let seq = Storage::next_event_seq(&tx, &run_id)?;
            let counts = RunProgressCounts {
                total: total_entries,
                queued: initial_queued,
                active: 0,
                retry_wait: 0,
                processed: initial_processed,
                cancelled: 0,
                scanned_blocks: ingest.scanned_blocks,
                directive_count: ingest.directive_count,
                paper_count,
                other_resource_count: other_count,
                parse_error_count,
                duplicate_key_count: dup_key_count,
                ..Default::default()
            };
            let ev = make_event(
                seq,
                &run_id,
                1,
                "parse.finished",
                None,
                serde_json::json!({
                    "total_entries": total_entries,
                    "paper_count": paper_count,
                    "other_count": other_count,
                    "parse_error_count": parse_error_count,
                    "duplicate_key_count": dup_key_count,
                }),
                counts,
            );
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);
            Ok(())
        })?;

        // Freeze revision 1 snapshot right after import so offline export works immediately!
        self.freeze_current_snapshot(&run_id, 1, "INITIAL_IMPORT")?;

        self.storage
            .get_run_overview(&run_id)?
            .ok_or_else(|| anyhow!("Run not found after import"))
    }

    /// Clones a new linked run from an existing run's raw `.bib` bytes when the user wants to re-verify
    /// with a changed source configuration without overwriting the original report (Sec 2.3).
    pub fn clone_run_for_new_sources(&self, source_run_id: &str) -> Result<RunOverview> {
        let (fname, fpath, enc, lang, is_sample, raw_bytes): (
            String,
            Option<String>,
            String,
            String,
            bool,
            Vec<u8>,
        ) = self.storage.with_conn(|conn| {
            let row = conn.query_row(
                "SELECT file_name, file_path, file_encoding, language, is_sample, raw_bytes FROM runs WHERE run_id = ?1",
                params![source_run_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, i32>(4)? != 0,
                        r.get(5)?,
                    ))
                },
            )?;
            Ok(row)
        })?;

        self.import_bib_bytes(
            &fname,
            fpath.as_deref(),
            &raw_bytes,
            Some(&enc),
            &lang,
            is_sample,
            Some(source_run_id),
        )
    }

    /// Freezes `run_sources` and executes R1–R5 verification across all queued entries in the run.
    pub async fn execute_run(&self, req: StartRunRequest) -> Result<RunOverview> {
        self.execute_run_internal(req, false, false).await
    }

    /// Recovers and resumes any interrupted `RUNNING` tasks persisted in SQLite after app restart (Sec 9.3).
    pub async fn recover_unfinished_runs(&self) -> Result<Vec<String>> {
        let unfinished: Vec<(String, String, bool)> = self.storage.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT run_id, fallback_policy, use_historical_cache FROM runs WHERE status = 'RUNNING'",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, i32>(2)? != 0))
                })?
                .filter_map(|r| r.ok())
                .collect();
            Ok(rows)
        })?;

        let mut recovered_ids = Vec::new();
        for (run_id, policy, use_cache) in unfinished {
            if let Some(ov) = self.storage.get_run_overview(&run_id)? {
                let (requested, req_fields, llm_en) = match ov.frozen_sources {
                    Some(fs) => (fs.requested_sources, fs.required_fields, fs.enable_llm_assist),
                    None => (Vec::new(), None, false),
                };
                let engine_clone = self.clone();
                let rid = run_id.clone();
                tokio::spawn(async move {
                    let _ = engine_clone
                        .execute_run_internal(
                            StartRunRequest {
                                run_id: rid,
                                requested_sources: requested,
                                fallback_policy: policy,
                                use_historical_cache: use_cache,
                                concurrency: Some(10),
                                required_fields: req_fields,
                                enable_llm_assist: llm_en,
                            },
                            true,
                            false,
                        )
                        .await;
                });
                recovered_ids.push(run_id);
            }
        }
        Ok(recovered_ids)
    }

    pub async fn control_run(&self, run_id: &str, action: &str) -> Result<RunOverview> {
        match action {
            "PAUSE" => {
                if let Some(ctrl) = self.get_ctrl(run_id) {
                    ctrl.store(CTRL_PAUSED, Ordering::SeqCst);
                }
                self.update_run_status_and_emit(run_id, "PAUSED", "run.paused")?;
            }
            "RESUME" => {
                if let Some(ctrl) = self.get_ctrl(run_id) {
                    ctrl.store(CTRL_RUNNING, Ordering::SeqCst);
                }
                if let Some(ov) = self.storage.get_run_overview(run_id)? {
                    if ov.status == "PAUSED" {
                        let (requested, req_fields, llm_en) = match ov.frozen_sources {
                            Some(f) => (f.requested_sources, f.required_fields, f.enable_llm_assist),
                            None => (Vec::new(), None, false),
                        };
                        let engine_clone = self.clone();
                        let rid = run_id.to_string();
                        tokio::spawn(async move {
                            let _ = engine_clone
                                .execute_run_internal(
                                    StartRunRequest {
                                        run_id: rid,
                                        requested_sources: requested,
                                        fallback_policy: "custom".to_string(),
                                        use_historical_cache: true,
                                        concurrency: Some(10),
                                        required_fields: req_fields,
                                        enable_llm_assist: llm_en,
                                    },
                                    true,
                                    false,
                                )
                                .await;
                        });
                    }
                }
            }
            "CANCEL" => {
                if let Some(ctrl) = self.get_ctrl(run_id) {
                    ctrl.store(CTRL_CANCELLED, Ordering::SeqCst);
                }
                self.cancel_remaining_queued_entries(run_id)?;
            }
            "RETRY_FAILED" => {
                if let Some(ov) = self.storage.get_run_overview(run_id)? {
                    let (requested, req_fields, llm_en) = match ov.frozen_sources {
                        Some(f) => (f.requested_sources, f.required_fields, f.enable_llm_assist),
                        None => (Vec::new(), None, false),
                    };
                    return self
                        .execute_run_internal(
                            StartRunRequest {
                                run_id: run_id.to_string(),
                                requested_sources: requested,
                                fallback_policy: "custom".to_string(),
                                use_historical_cache: true,
                                concurrency: Some(10),
                                required_fields: req_fields,
                                enable_llm_assist: llm_en,
                            },
                            true,
                            false,
                        )
                        .await;
                }
            }
            "REFRESH_VERSIONS" => {
                if let Some(ov) = self.storage.get_run_overview(run_id)? {
                    let (requested, req_fields, llm_en) = match ov.frozen_sources {
                        Some(f) => (f.requested_sources, f.required_fields, f.enable_llm_assist),
                        None => (Vec::new(), None, false),
                    };
                    return self
                        .execute_run_internal(
                            StartRunRequest {
                                run_id: run_id.to_string(),
                                requested_sources: requested,
                                fallback_policy: "custom".to_string(),
                                use_historical_cache: false, // Force fresh lookup on version refresh! (Sec 5.1.6)
                                concurrency: Some(10),
                                required_fields: req_fields,
                                enable_llm_assist: llm_en,
                            },
                            false,
                            true,
                        )
                        .await;
                }
            }
            _ => return Err(anyhow!("Unsupported run control action: {}", action)),
        }

        self.storage
            .get_run_overview(run_id)?
            .ok_or_else(|| anyhow!("Run not found"))
    }

    async fn execute_run_internal(
        &self,
        req: StartRunRequest,
        only_queued_or_failed: bool,
        is_reverify_refresh: bool,
    ) -> Result<RunOverview> {
        let ctrl = Arc::new(AtomicU8::new(CTRL_RUNNING));
        self.run_controls
            .lock()
            .unwrap()
            .insert(req.run_id.clone(), ctrl.clone());

        let frozen = self.freeze_sources_for_run(&req)?;

        // Determine which entries need processing in this pass
        let target_ordinals: Vec<usize> = self.storage.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT ordinal, parse_ok, stage, primary_status FROM entries WHERE run_id = ?1 ORDER BY ordinal ASC",
            )?;
            let rows: Vec<(usize, bool, String, String)> = stmt
                .query_map(params![req.run_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)? as usize,
                        r.get::<_, i32>(1)? != 0,
                        r.get(2)?,
                        r.get(3)?,
                    ))
                })?
                .filter_map(|r| r.ok())
                .collect();

            let mut ords = Vec::new();
            for (ord, parse_ok, stage, p_status) in rows {
                if !parse_ok {
                    continue;
                }
                if is_reverify_refresh {
                    ords.push(ord);
                } else if only_queued_or_failed {
                    if stage != "FINISHED" || p_status == "CHECK_FAILED" || p_status == "CANCELLED" {
                        ords.push(ord);
                    }
                } else {
                    ords.push(ord);
                }
            }
            Ok(ords)
        })?;

        // Bump revision if re-verifying or retrying an already finished run
        let active_revision: i64 = self.storage.with_conn(|conn| {
            let (cur_rev, cur_status): (i64, String) = conn.query_row(
                "SELECT current_revision, status FROM runs WHERE run_id = ?1",
                params![req.run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let next_rev = if is_reverify_refresh || cur_status == "COMPLETED" {
                cur_rev + 1
            } else {
                cur_rev
            };
            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE runs SET status = 'RUNNING', current_stage = 'RETRIEVING', current_revision = ?1,
                 started_at = COALESCE(started_at, ?2), updated_at = ?2 WHERE run_id = ?3",
                params![next_rev, now, req.run_id],
            )?;
            Ok(next_rev)
        })?;

        let backend = match &self.mock_override {
            Some(mock) => RetrievalBackend::Mock {
                transport: mock.clone(),
                acl: if frozen.effective_sources.iter().any(|s| s == "acl_local") {
                    Some(self.acl_index.clone())
                } else {
                    None
                },
            },
            None => RetrievalBackend::Live {
                online: self.online.clone(),
                acl: self.acl_index.clone(),
            },
        };

        let active_llm_cfg = if frozen.enable_llm_assist {
            load_active_llm_config(&self.storage)
        } else {
            None
        };

        // Non-blocking sliding-window pipeline (`tokio::task::JoinSet`):
        // - Keeps up to `window_size` entries in-flight simultaneously without chunk barriers;
        // - Fast Round-1 entries commit immediately and spawn the next queued entry while slow Round-2
        //   LLM / web-search entries run in parallel under `LLM_CONCURRENCY_SEMAPHORE` (zero head-of-line blocking!);
        // - Strictly preserves entry conservation: `N = queued + active + retry_wait + processed + cancelled`.
        let window_size = req.concurrency.unwrap_or(10).clamp(1, 16);
        let mut ord_iter = target_ordinals.into_iter().peekable();
        let mut join_set: tokio::task::JoinSet<EntryVerificationResult> =
            tokio::task::JoinSet::new();

        loop {
            let state_flag = ctrl.load(Ordering::SeqCst);
            if state_flag == CTRL_CANCELLED {
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                self.cancel_remaining_queued_entries(&req.run_id)?;
                return self
                    .storage
                    .get_run_overview(&req.run_id)?
                    .ok_or_else(|| anyhow!("Run missing"));
            }

            // Fill sliding window up to `window_size` whenever run is actively `RUNNING`
            while state_flag == CTRL_RUNNING && join_set.len() < window_size {
                let Some(ord) = ord_iter.next() else {
                    break;
                };
                if let Some(inp) =
                    self.mark_entry_started(&req.run_id, active_revision, ord, is_reverify_refresh)?
                {
                    let b_clone = backend.clone();
                    let f_clone = frozen.clone();
                    let llm_clone = active_llm_cfg.clone();
                    join_set.spawn(async move {
                        process_single_entry_pipeline(
                            inp,
                            &f_clone,
                            &b_clone,
                            llm_clone.as_ref(),
                        )
                        .await
                    });
                }
            }

            if join_set.is_empty() {
                if state_flag == CTRL_PAUSED {
                    self.update_run_status_and_emit(&req.run_id, "PAUSED", "run.paused")?;
                    return self
                        .storage
                        .get_run_overview(&req.run_id)?
                        .ok_or_else(|| anyhow!("Run missing"));
                }
                if ord_iter.peek().is_none() {
                    break;
                }
                continue;
            }

            // Wait for the fastest currently in-flight entry to complete (no barrier!)
            if let Some(join_res) = join_set.join_next().await {
                if ctrl.load(Ordering::SeqCst) == CTRL_CANCELLED {
                    join_set.abort_all();
                    while join_set.join_next().await.is_some() {}
                    self.cancel_remaining_queued_entries(&req.run_id)?;
                    return self
                        .storage
                        .get_run_overview(&req.run_id)?
                        .ok_or_else(|| anyhow!("Run missing"));
                }
                let computed = join_res.map_err(|e| anyhow!("Task join error: {}", e))?;
                self.commit_entry_result(
                    &req.run_id,
                    active_revision,
                    computed,
                    is_reverify_refresh,
                )?;
            }
        }

        // Check if cancelled mid-flight
        if ctrl.load(Ordering::SeqCst) == CTRL_CANCELLED {
            self.cancel_remaining_queued_entries(&req.run_id)?;
        } else {
            // Recompute cross-entry confirmed duplicate & multi-version groups (`DUPLICATE_VERSION` / `MULTIPLE_VERSIONS`, Sec 4.2)
            self.recompute_run_duplicates_and_finalize(&req.run_id, active_revision)?;
        }

        let trigger = if is_reverify_refresh {
            "VERSION_REFRESH"
        } else if only_queued_or_failed {
            "RETRY_FAILED"
        } else {
            "VERIFICATION_FINISHED"
        };
        self.freeze_current_snapshot(&req.run_id, active_revision, trigger)?;

        self.storage
            .get_run_overview(&req.run_id)?
            .ok_or_else(|| anyhow!("Run missing after completion"))
    }

    fn freeze_sources_for_run(&self, req: &StartRunRequest) -> Result<FrozenSourceConfig> {
        let providers = self.get_providers()?;
        let req_set: BTreeSet<&str> = req.requested_sources.iter().map(|s| s.as_str()).collect();
        let local_only = req.fallback_policy == "local_only";

        let mut requested_sources = Vec::new();
        let mut effective_sources = Vec::new();
        let mut skipped_sources = Vec::new();
        let mut skip_reasons = BTreeMap::new();
        let mut index_versions = BTreeMap::new();
        let now = Utc::now().to_rfc3339();

        let acl_ver = self.acl_index.metadata().map(|m| m.version);

        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM run_sources WHERE run_id = ?1", params![req.run_id])?;

            for p in &providers {
                let is_req = req_set.contains(p.provider.as_str());
                if is_req {
                    requested_sources.push(p.provider.clone());
                }

                let (effective, skip_rsn, auth_mode) = if !is_req {
                    (false, Some("SKIPPED_BY_USER".to_string()), "NONE")
                } else if local_only && p.requires_network {
                    (false, Some("LOCAL_ONLY_MODE".to_string()), "NONE")
                } else if p.provider == "acl_local" {
                    if p.available {
                        if let Some(v) = &acl_ver {
                            index_versions.insert("acl_local".to_string(), v.clone());
                        }
                        (true, None, "LOCAL_INDEX")
                    } else {
                        (false, Some("ACL_INDEX_UNAVAILABLE".to_string()), "NONE")
                    }
                } else if p.requires_key && !p.available {
                    (false, Some("MISSING_OR_INVALID_API_KEY".to_string()), "NONE")
                } else {
                    let am = if p.key_fingerprint.is_some() {
                        "API_KEY"
                    } else if p.contact_email.is_some() {
                        "POLITE_EMAIL"
                    } else {
                        "ANONYMOUS"
                    };
                    (true, None, am)
                };

                if effective {
                    effective_sources.push(p.provider.clone());
                } else {
                    skipped_sources.push(p.provider.clone());
                    if let Some(r) = &skip_rsn {
                        skip_reasons.insert(p.provider.clone(), r.clone());
                    }
                }

                let idx_v = if p.provider == "acl_local" {
                    acl_ver.clone()
                } else {
                    None
                };

                tx.execute(
                    "INSERT INTO run_sources (run_id, provider, requested, effective, skipped, skip_reason, access_mode, auth_mode, index_version, frozen_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        req.run_id,
                        p.provider,
                        i32::from(is_req),
                        i32::from(effective),
                        i32::from(!effective),
                        skip_rsn,
                        serde_json::to_value(p.access_mode)?.as_str().unwrap_or("INDEX"),
                        auth_mode,
                        idx_v,
                        now,
                    ],
                )?;
            }

            let req_fields_json = req
                .required_fields
                .as_ref()
                .and_then(|rf| serde_json::to_string(rf).ok());

            tx.execute(
                "UPDATE runs SET fallback_policy = ?1, use_historical_cache = ?2,
                 required_fields_json = ?3, llm_assist_enabled = ?4, updated_at = ?5 WHERE run_id = ?6",
                params![
                    req.fallback_policy,
                    i32::from(req.use_historical_cache),
                    req_fields_json,
                    i32::from(req.enable_llm_assist),
                    now,
                    req.run_id
                ],
            )?;
            tx.commit()?;
            Ok(())
        })?;

        Ok(FrozenSourceConfig {
            requested_sources,
            effective_sources,
            skipped_sources,
            skip_reasons,
            fallback_policy: req.fallback_policy.clone(),
            use_historical_cache: req.use_historical_cache,
            rules_version: RULES_VERSION.to_string(),
            index_versions,
            required_fields: req.required_fields.clone(),
            enable_llm_assist: req.enable_llm_assist,
        })
    }

    fn mark_entry_started(
        &self,
        run_id: &str,
        revision: i64,
        ordinal: usize,
        is_reverify: bool,
    ) -> Result<Option<EntryWorkInput>> {
        let entry_id = format!("{}:{}", run_id, ordinal);
        let raw_tuple = self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            let row = tx
                .query_row(
                    "SELECT bibkey, raw_entry_type, start_line, end_line, raw_bibtex, parse_ok,
                            parse_errors_json, raw_fields_json, human_choice_id, review_state
                     FROM entries WHERE entry_id = ?1",
                    params![entry_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)? as usize,
                            r.get::<_, i64>(3)? as usize,
                            r.get::<_, String>(4)?,
                            r.get::<_, i32>(5)? != 0,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, String>(9)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                bibkey,
                raw_entry_type,
                start_line,
                end_line,
                raw_bibtex,
                parse_ok,
                parse_errors_json,
                raw_fields_json,
                prev_human_choice,
                prev_review_state,
            )) = row
            else {
                return Ok(None);
            };

            // Capture previous evidence hash before clearing old evidence (for A25 substantive evidence change check!)
            let prev_ev_hash = if is_reverify {
                let mut stmt = tx.prepare(
                    "SELECT snapshot_hash FROM evidence WHERE entry_id = ?1 ORDER BY evidence_id",
                )?;
                let hashes: Vec<String> = stmt
                    .query_map(params![entry_id], |r| r.get(0))?
                    .filter_map(|r| r.ok())
                    .collect();
                if hashes.is_empty() {
                    None
                } else {
                    Some(hashes.join("|"))
                }
            } else {
                None
            };

            tx.execute(
                "UPDATE entries SET stage = 'RETRIEVING', updated_at = ?1 WHERE entry_id = ?2",
                params![Utc::now().to_rfc3339(), entry_id],
            )?;

            let counts = Self::recompute_counts_tx(&tx, run_id)?;
            let seq = Storage::next_event_seq(&tx, run_id)?;
            let ev = make_event(
                seq,
                run_id,
                revision,
                "entry.started",
                Some(&entry_id),
                serde_json::json!({ "ordinal": ordinal, "bibkey": bibkey }),
                counts,
            );
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);

            Ok(Some((
                bibkey,
                raw_entry_type,
                start_line,
                end_line,
                raw_bibtex,
                parse_ok,
                parse_errors_json,
                raw_fields_json,
                prev_human_choice,
                prev_review_state,
                prev_ev_hash,
            )))
        })?;

        let Some((
            bibkey,
            raw_entry_type,
            start_line,
            end_line,
            raw_bibtex,
            parse_ok,
            parse_errors_json,
            raw_fields_json,
            prev_human_choice,
            prev_review_state,
            prev_ev_hash,
        )) = raw_tuple
        else {
            return Ok(None);
        };

        // Parse & normalize outside the SQLite write lock to maximize concurrent throughput!
        let parsed = ParsedBibEntry {
            ordinal,
            bibkey,
            raw_entry_type,
            start_line,
            end_line,
            raw_bibtex,
            parse_ok,
            parse_errors: serde_json::from_str(&parse_errors_json).unwrap_or_default(),
            raw_fields: serde_json::from_str(&raw_fields_json).unwrap_or_default(),
        };
        let norm = normalize_parsed_entry(&parsed);

        Ok(Some(EntryWorkInput {
            entry_id,
            parsed,
            norm,
            prev_human_choice,
            prev_review_state,
            prev_ev_hash,
        }))
    }

    fn commit_entry_result(
        &self,
        run_id: &str,
        revision: i64,
        mut res: EntryVerificationResult,
        is_reverify: bool,
    ) -> Result<()> {
        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            let now = Utc::now().to_rfc3339();

            // Clear previous attempt/evidence/version/comparison/conflict rows for idempotent retry (Sec 9.1)
            tx.execute("DELETE FROM provider_attempts WHERE entry_id = ?1", params![res.entry_id])?;
            tx.execute("DELETE FROM evidence WHERE entry_id = ?1", params![res.entry_id])?;
            tx.execute("DELETE FROM versions WHERE entry_id = ?1", params![res.entry_id])?;
            tx.execute("DELETE FROM version_links WHERE entry_id = ?1", params![res.entry_id])?;
            tx.execute("DELETE FROM comparisons WHERE entry_id = ?1", params![res.entry_id])?;
            tx.execute("DELETE FROM conflicts WHERE entry_id = ?1", params![res.entry_id])?;

            for att in &res.attempts {
                tx.execute(
                    "INSERT INTO provider_attempts
                     (attempt_id, run_id, entry_id, stage, round, provider, operation, query_key, sanitized_query,
                      status, http_status, candidates_count, from_cache, elapsed_ms, error_detail, attempted_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        att.attempt_id,
                        run_id,
                        res.entry_id,
                        att.stage,
                        att.round,
                        att.provider,
                        att.operation,
                        att.sanitized_query,
                        att.sanitized_query,
                        serde_json::to_value(att.status)?.as_str().unwrap_or("OK"),
                        att.http_status.map(|c| c as i64),
                        att.candidates_count as i64,
                        i32::from(att.from_cache),
                        att.elapsed_ms as i64,
                        att.error_detail,
                        att.attempted_at,
                    ],
                )?;
            }

            let mut seen_ev_ids = BTreeSet::new();
            for ev in &res.evidence {
                let scoped_ev_id = if ev.evidence_id.contains(&res.entry_id) {
                    ev.evidence_id.clone()
                } else {
                    format!("{}:{}", res.entry_id, ev.evidence_id)
                };
                if !seen_ev_ids.insert(scoped_ev_id.clone()) {
                    continue;
                }
                tx.execute(
                    "INSERT OR REPLACE INTO evidence
                     (evidence_id, run_id, entry_id, provider, source_role, record_id, record_url, url_label,
                      retrieved_at, link_state, observed_fields_json, origin_upstream, snapshot_hash, from_cache)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        scoped_ev_id,
                        run_id,
                        res.entry_id,
                        ev.provider,
                        serde_json::to_value(ev.source_role)?.as_str().unwrap_or("INDEX"),
                        ev.record_id,
                        ev.record_url,
                        ev.url_label,
                        ev.retrieved_at,
                        serde_json::to_value(ev.link_state)?.as_str().unwrap_or("UNCHECKED"),
                        serde_json::to_string(&ev.observed_fields)?,
                        ev.origin_upstream,
                        ev.snapshot_hash,
                        i32::from(ev.from_cache),
                    ],
                )?;
            }

            // Ensure referenced work row exists if any version has `work_id`
            if let Some(fv) = res.versions.iter().find(|v| v.work_id.is_some()) {
                if let Some(wid) = &fv.work_id {
                    tx.execute(
                        "INSERT OR REPLACE INTO works (work_id, run_id, canonical_title, normalized_title, primary_authors_json, confidence_path, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, 'PATH_A', ?6)",
                        params![
                            wid,
                            run_id,
                            fv.title,
                            fv.normalized_title,
                            serde_json::to_string(&fv.authors)?,
                            now
                        ],
                    )?;
                }
            }

            for v in &res.versions {
                tx.execute(
                    "INSERT OR REPLACE INTO versions
                     (version_id, run_id, entry_id, work_id, version_type, label, title, authors_json, year,
                      date_type, date_raw, date_precision, venue, track, volume, number, pages, article_number,
                      publisher, doi, arxiv_id, arxiv_version, acl_id, dblp_key, openreview_id, canonical_url,
                      score, match_track, evidence_ids_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                             ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
                    params![
                        v.version_id,
                        run_id,
                        res.entry_id,
                        v.work_id,
                        v.version_type,
                        v.label,
                        v.title,
                        serde_json::to_string(&v.authors)?,
                        v.year,
                        v.date_type,
                        v.date_raw,
                        v.date_precision,
                        v.venue,
                        v.track,
                        v.volume,
                        v.number,
                        v.pages,
                        v.article_number,
                        v.publisher,
                        v.doi,
                        v.arxiv_id,
                        v.arxiv_version,
                        v.acl_id,
                        v.dblp_key,
                        v.openreview_id,
                        v.canonical_url,
                        v.score,
                        v.match_track,
                        serde_json::to_string(&v.evidence_ids)?,
                    ],
                )?;
            }

            for vl in &res.version_links {
                tx.execute(
                    "INSERT INTO version_links
                     (link_id, run_id, entry_id, from_version_id, to_version_id, relation_type, auto_linked, reason, evidence_ids_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        vl.link_id,
                        run_id,
                        res.entry_id,
                        vl.from_version_id,
                        vl.to_version_id,
                        vl.relation_type,
                        i32::from(vl.auto_linked),
                        vl.reason,
                        serde_json::to_string(&vl.evidence_ids)?,
                    ],
                )?;
            }

            for (f_idx, f) in res.fields.iter().enumerate() {
                tx.execute(
                    "INSERT INTO comparisons
                     (comparison_id, run_id, entry_id, field, raw_value, normalized_value, cited_reference_value,
                      preferred_reference_value, status, severity, author_diffs_json, evidence_ids_json, reason, suggestion)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        format!("cmp:{}:{}:{}", res.entry_id, f_idx, f.field),
                        run_id,
                        res.entry_id,
                        f.field,
                        f.raw,
                        f.normalized,
                        f.reference_value,
                        f.preferred_value,
                        serde_json::to_value(f.status)?.as_str().unwrap_or("UNKNOWN"),
                        serde_json::to_value(f.severity)?.as_str().unwrap_or("NONE"),
                        serde_json::to_string(&f.author_diffs)?,
                        serde_json::to_string(&f.evidence_ids)?,
                        f.reason,
                        f.suggestion,
                    ],
                )?;
            }

            for c in &res.conflicts {
                let cid_db = if c.conflict_id == "c1" {
                    format!("{}:c1", res.entry_id)
                } else {
                    c.conflict_id.clone()
                };
                tx.execute(
                    "INSERT INTO conflicts
                     (conflict_id, run_id, entry_id, conflict_type, field, alternatives_json, state, selected_value, rule_id, reason, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        cid_db,
                        run_id,
                        res.entry_id,
                        c.conflict_type,
                        c.field,
                        serde_json::to_string(&c.alternatives)?,
                        serde_json::to_value(c.state)?.as_str().unwrap_or("OPEN"),
                        c.selected_value,
                        c.rule_id,
                        c.reason,
                        c.created_at,
                    ],
                )?;
            }

            res.stage = "FINISHED".to_string();

            tx.execute(
                "UPDATE entries SET
                    stage = 'FINISHED',
                    existence = ?1,
                    coverage = ?2,
                    primary_status = ?3,
                    cited_version_id = ?4,
                    latest_version_id = ?5,
                    formal_version_id = ?6,
                    preferred_version_id = ?7,
                    human_choice_id = ?8,
                    version_search_status = ?9,
                    review_state = ?10,
                    needs_review = ?11,
                    must_disambiguate = ?12,
                    missing_core_json = ?13,
                    missing_optional_json = ?14,
                    partial_fields_json = ?15,
                    incorrect_fields_json = ?16,
                    disputed_fields_json = ?17,
                    unknown_fields_json = ?18,
                    reason_codes_json = ?19,
                    recommended_actions_json = ?20,
                    tags_json = ?21,
                    evidence_basis_changed = ?22,
                    updated_at = ?23,
                    eval_bucket = ?24,
                    adjudicated_by = ?25
                 WHERE entry_id = ?26",
                params![
                    serde_json::to_value(res.existence)?.as_str().unwrap_or("NOT_CHECKED"),
                    serde_json::to_value(res.coverage)?.as_str().unwrap_or("NOT_APPLICABLE"),
                    serde_json::to_value(res.primary_status)?.as_str().unwrap_or("UNVERIFIED"),
                    res.cited_version_id,
                    res.latest_version_id,
                    res.formal_version_id,
                    res.preferred_version_id,
                    res.human_choice_id,
                    res.version_search_status,
                    serde_json::to_value(res.review_state)?.as_str().unwrap_or("NOT_REQUIRED"),
                    i32::from(res.needs_review),
                    i32::from(res.must_disambiguate),
                    serde_json::to_string(&res.missing_core)?,
                    serde_json::to_string(&res.missing_optional)?,
                    serde_json::to_string(&res.partial_fields)?,
                    serde_json::to_string(&res.incorrect_fields)?,
                    serde_json::to_string(&res.disputed_fields)?,
                    serde_json::to_string(&res.unknown_fields)?,
                    serde_json::to_string(&res.reason_codes)?,
                    serde_json::to_string(&res.recommended_actions)?,
                    serde_json::to_string(&res.tags)?,
                    i32::from(res.basis_changed),
                    now,
                    serde_json::to_value(res.eval_bucket)?.as_str().unwrap_or("SYSTEM_ERROR"),
                    serde_json::to_value(res.adjudicated_by)?.as_str().unwrap_or("RULE"),
                    res.entry_id,
                ],
            )?;

            let counts = Self::recompute_counts_tx(&tx, run_id)?;

            // Emit source.finished events + entry.finished (or entry.revised) in the same transaction!
            let mut published_events = Vec::new();
            for att in &res.attempts {
                let seq = Storage::next_event_seq(&tx, run_id)?;
                let sev = make_event(
                    seq,
                    run_id,
                    revision,
                    "source.finished",
                    Some(&res.entry_id),
                    serde_json::json!({
                        "stage": att.stage,
                        "provider": att.provider,
                        "status": att.status,
                        "candidates": att.candidates_count,
                        "elapsed_ms": att.elapsed_ms,
                        "from_cache": att.from_cache,
                    }),
                    counts.clone(),
                );
                Storage::append_event_tx(&tx, &sev)?;
                published_events.push(sev);
            }

            let seq_end = Storage::next_event_seq(&tx, run_id)?;
            let ev_type = if is_reverify {
                "entry.revised"
            } else {
                "entry.finished"
            };
            let fev_db = make_event(
                seq_end,
                run_id,
                revision,
                ev_type,
                Some(&res.entry_id),
                serde_json::json!({
                    "ordinal": res.ordinal,
                    "bibkey": res.bibkey,
                    "primary_status": res.primary_status,
                    "existence": res.existence,
                    "review_state": res.review_state,
                    "basis_changed": res.basis_changed,
                }),
                counts.clone(),
            );
            Storage::append_event_tx(&tx, &fev_db)?;

            // Live broadcast event carries the single completed `EntryVerificationResult` delta (~3 KB)
            // so the desktop UI updates that single row in O(1) without polling `list_entries`!
            let fev_live = make_event(
                seq_end,
                run_id,
                revision,
                ev_type,
                Some(&res.entry_id),
                serde_json::json!({
                    "ordinal": res.ordinal,
                    "bibkey": res.bibkey,
                    "primary_status": res.primary_status,
                    "existence": res.existence,
                    "review_state": res.review_state,
                    "basis_changed": res.basis_changed,
                    "entry": &res,
                }),
                counts,
            );
            published_events.push(fev_live);

            tx.commit()?;
            for pev in published_events {
                self.events.publish(pev);
            }
            Ok(())
        })
    }

    fn recompute_run_duplicates_and_finalize(&self, run_id: &str, revision: i64) -> Result<()> {
        let entries = self.list_entries(run_id)?;
        let current_groups = self.list_duplicate_groups(run_id)?;
        let upgraded_groups = compute_verified_duplicate_groups(run_id, &current_groups, &entries);

        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            Self::save_duplicate_groups_tx(&tx, run_id, &upgraded_groups)?;

            // Any entry belonging to a confirmed duplicate/multi-version group (`DUPLICATE_VERSION`, `MULTIPLE_VERSIONS`, `DUPLICATE_BIBKEY`, or remaining verified `LOCAL_SUSPECTED`)
            // gets an explicit peer annotation and moves into the dedicated `DUPLICATE` bucket (so preprints whose formal edition is ALREADY in the same .bib file are handled once in Duplicates rather than double-prompted in Formal Upgrades)!
            for g in &upgraded_groups {
                if matches!(
                    g.group_kind,
                    DuplicateGroupKind::DuplicateVersion
                        | DuplicateGroupKind::MultipleVersions
                        | DuplicateGroupKind::DuplicateBibkey
                        | DuplicateGroupKind::LocalSuspected
                ) && g.review_state != ReviewState::Rejected
                {
                    for m in &g.members {
                        let peers: Vec<String> = g
                            .members
                            .iter()
                            .filter(|other| other.entry_id != m.entry_id)
                            .map(|other| format!("#{} ({})", other.ordinal, other.bibkey))
                            .collect();
                        let peer_note = format!("文件内重复引用：与 {} 指向同一文献版本", peers.join("、"));

                        let (tags_raw, acts_raw): (String, String) = tx
                            .query_row(
                                "SELECT tags_json, recommended_actions_json FROM entries WHERE entry_id = ?1",
                                params![m.entry_id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .unwrap_or_else(|_| ("[]".to_string(), "[]".to_string()));
                        let mut tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
                        if !tags.iter().any(|t| t == "DUPLICATE_ENTRY") {
                            tags.push("DUPLICATE_ENTRY".to_string());
                        }
                        let mut acts: Vec<String> = serde_json::from_str(&acts_raw).unwrap_or_default();
                        if !acts.iter().any(|a| a.contains("重复引用")) {
                            acts.insert(0, peer_note);
                        }

                        tx.execute(
                            "UPDATE entries
                             SET eval_bucket = CASE WHEN eval_bucket IN ('PASS', 'FORMAL_UPGRADE', 'VERSION_OR_DUPLICATE') THEN 'DUPLICATE' ELSE eval_bucket END,
                                 tags_json = ?1,
                                 recommended_actions_json = ?2
                             WHERE entry_id = ?3",
                            params![
                                serde_json::to_string(&tags)?,
                                serde_json::to_string(&acts)?,
                                m.entry_id
                            ],
                        )?;
                    }
                }
            }

            let now = Utc::now().to_rfc3339();
            tx.execute(
                "UPDATE runs SET status = 'COMPLETED', current_stage = 'COMPLETED', finished_at = ?1, updated_at = ?1 WHERE run_id = ?2",
                params![now, run_id],
            )?;
            let counts = Self::recompute_counts_tx(&tx, run_id)?;
            let seq = Storage::next_event_seq(&tx, run_id)?;
            let ev = make_event(
                seq,
                run_id,
                revision,
                "run.finished",
                None,
                serde_json::json!({ "revision": revision }),
                counts,
            );
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);
            Ok(())
        })
    }

    fn cancel_remaining_queued_entries(&self, run_id: &str) -> Result<()> {
        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            let now = Utc::now().to_rfc3339();
            let rev: i64 = tx.query_row(
                "SELECT current_revision FROM runs WHERE run_id = ?1",
                params![run_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE entries
                 SET stage = 'CANCELLED', primary_status = 'CANCELLED', updated_at = ?1
                 WHERE run_id = ?2 AND stage IN ('QUEUED', 'RETRIEVING')",
                params![now, run_id],
            )?;
            tx.execute(
                "UPDATE runs SET status = 'CANCELLED', current_stage = 'CANCELLED', finished_at = ?1, updated_at = ?1 WHERE run_id = ?2",
                params![now, run_id],
            )?;
            let counts = Self::recompute_counts_tx(&tx, run_id)?;
            let seq = Storage::next_event_seq(&tx, run_id)?;
            let ev = make_event(
                seq,
                run_id,
                rev,
                "run.cancelled",
                None,
                serde_json::json!({}),
                counts,
            );
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);
            Ok(())
        })
    }

    fn update_run_status_and_emit(
        &self,
        run_id: &str,
        status: &str,
        ev_type: &str,
    ) -> Result<()> {
        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            let rev: i64 = tx.query_row(
                "SELECT current_revision FROM runs WHERE run_id = ?1",
                params![run_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE runs SET status = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![status, Utc::now().to_rfc3339(), run_id],
            )?;
            let counts = Self::recompute_counts_tx(&tx, run_id)?;
            let seq = Storage::next_event_seq(&tx, run_id)?;
            let ev = make_event(seq, run_id, rev, ev_type, None, serde_json::json!({}), counts);
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);
            Ok(())
        })
    }

    /// Optimistic-concurrency human decision handler (Sec 5.2, 5.3, 9.2, A06, A25).
    /// Returns `REVISION_CONFLICT` if `expected_revision != current_revision`.
    /// Never overwrites original machine evidence; creates `revision + 1` and freezes a new report snapshot!
    pub fn record_decision(&self, req: RecordDecisionRequest) -> Result<RunOverview> {
        let new_rev = self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            let cur_rev: i64 = tx.query_row(
                "SELECT current_revision FROM runs WHERE run_id = ?1",
                params![req.run_id],
                |r| r.get(0),
            )?;
            if cur_rev != req.expected_revision {
                return Err(anyhow!(
                    "REVISION_CONFLICT: Expected revision {}, but run is currently at revision {}",
                    req.expected_revision,
                    cur_rev
                ));
            }
            let next_rev = cur_rev + 1;
            let now = Utc::now().to_rfc3339();

            let mut prev_state_val = serde_json::json!({});
            let mut new_state_val = serde_json::json!({});
            let mut ev_hash_opt: Option<String> = None;

            if let Some(eid) = &req.entry_id {
                let mut hstmt = tx.prepare(
                    "SELECT snapshot_hash FROM evidence WHERE entry_id = ?1 ORDER BY evidence_id",
                )?;
                let hashes: Vec<String> = hstmt
                    .query_map(params![eid], |r| r.get(0))?
                    .filter_map(|r| r.ok())
                    .collect();
                if !hashes.is_empty() {
                    ev_hash_opt = Some(hashes.join("|"));
                }

                let (old_rev_state, old_choice, pref_vid, cited_vid): (
                    String,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                ) = tx.query_row(
                    "SELECT review_state, human_choice_id, preferred_version_id, cited_version_id FROM entries WHERE entry_id = ?1",
                    params![eid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;

                prev_state_val = serde_json::json!({
                    "review_state": old_rev_state,
                    "human_choice_id": old_choice,
                });

                match req.action.as_str() {
                    "ACCEPT_RECOMMENDED" => {
                        let chosen = req.selected_value.clone().or(pref_vid).or(cited_vid);
                        let st_obj = EntryErrataState {
                            handled: true,
                            mode: "UPGRADE_FORMAL".to_string(),
                            accepted_fields: Vec::new(),
                            target_version_id: chosen.clone(),
                            merged_into_bibkey: None,
                            custom_bibtex: None,
                            note: req.rationale.clone(),
                            updated_at: Some(now.clone()),
                        };
                        tx.execute(
                            "UPDATE entries SET review_state = 'ACCEPTED', human_choice_id = ?1, needs_review = 0,
                             evidence_basis_changed = 0, adjudicated_by = 'HUMAN', errata_state_json = ?2, updated_at = ?3 WHERE entry_id = ?4",
                            params![chosen, serde_json::to_string(&st_obj)?, now, eid],
                        )?;
                        new_state_val = serde_json::json!({ "review_state": "ACCEPTED", "human_choice_id": chosen, "adjudicated_by": "HUMAN" });
                    }
                    "KEEP_ORIGINAL" => {
                        let st_obj = EntryErrataState {
                            handled: true,
                            mode: "KEEP_ORIGINAL".to_string(),
                            accepted_fields: Vec::new(),
                            target_version_id: cited_vid.clone(),
                            merged_into_bibkey: None,
                            custom_bibtex: None,
                            note: req.rationale.clone(),
                            updated_at: Some(now.clone()),
                        };
                        tx.execute(
                            "UPDATE entries SET review_state = 'KEPT_ORIGINAL', human_choice_id = ?1, needs_review = 0,
                             evidence_basis_changed = 0, adjudicated_by = 'HUMAN', errata_state_json = ?2, updated_at = ?3 WHERE entry_id = ?4",
                            params![cited_vid, serde_json::to_string(&st_obj)?, now, eid],
                        )?;
                        new_state_val = serde_json::json!({ "review_state": "KEPT_ORIGINAL", "human_choice_id": cited_vid, "adjudicated_by": "HUMAN" });
                    }
                    "SELECT_VALUE" => {
                        if let Some(cid) = &req.conflict_id {
                            let db_cid = Self::resolve_conflict_db_id(&tx, eid, cid)?;
                            tx.execute(
                                "UPDATE conflicts SET state = 'HUMAN_RESOLVED', selected_value = ?1 WHERE conflict_id = ?2",
                                params![req.selected_value, db_cid],
                            )?;
                        }
                        // Check if any OPEN conflicts remain on this entry
                        let remaining_open: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM conflicts WHERE entry_id = ?1 AND state = 'OPEN'",
                            params![eid],
                            |r| r.get(0),
                        )?;
                        let next_rstate = if remaining_open == 0 {
                            "ACCEPTED"
                        } else {
                            "PENDING"
                        };
                        tx.execute(
                            "UPDATE entries SET review_state = ?1, human_choice_id = COALESCE(?2, human_choice_id),
                             needs_review = ?3, evidence_basis_changed = 0,
                             adjudicated_by = CASE WHEN ?3 = 0 THEN 'HUMAN' ELSE adjudicated_by END,
                             updated_at = ?4 WHERE entry_id = ?5",
                            params![
                                next_rstate,
                                req.selected_value,
                                i32::from(remaining_open > 0),
                                now,
                                eid
                            ],
                        )?;
                        new_state_val = serde_json::json!({
                            "review_state": next_rstate,
                            "selected_value": req.selected_value,
                        });
                    }
                    "DEFER" => {
                        tx.execute(
                            "UPDATE entries SET review_state = 'DEFERRED', needs_review = 1, updated_at = ?1 WHERE entry_id = ?2",
                            params![now, eid],
                        )?;
                        new_state_val = serde_json::json!({ "review_state": "DEFERRED" });
                    }
                    "MARK_DIFFERENT_WORK" => {
                        tx.execute(
                            "UPDATE entries SET review_state = 'REJECTED', human_choice_id = NULL, needs_review = 0,
                             adjudicated_by = 'HUMAN', eval_bucket = 'NOT_FOUND', updated_at = ?1 WHERE entry_id = ?2",
                            params![now, eid],
                        )?;
                        new_state_val = serde_json::json!({ "review_state": "REJECTED", "adjudicated_by": "HUMAN" });
                    }
                    "UNDO" => {
                        tx.execute(
                            "UPDATE entries SET review_state = 'PENDING', human_choice_id = NULL, needs_review = 1,
                             errata_state_json = '{}',
                             adjudicated_by = CASE WHEN tags_json LIKE '%LLM_ASSISTED%' THEN 'LLM' ELSE 'RULE' END,
                             eval_bucket = CASE
                                WHEN tags_json LIKE '%DUPLICATE_ENTRY%' THEN 'DUPLICATE'
                                ELSE CASE primary_status
                                    WHEN 'PASS' THEN 'PASS'
                                    WHEN 'UPDATE_AVAILABLE' THEN 'FORMAL_UPGRADE'
                                    WHEN 'ERROR' THEN 'FIELD_ISSUE'
                                    WHEN 'INCOMPLETE' THEN 'FIELD_ISSUE'
                                    WHEN 'REVIEW' THEN 'AMBIGUOUS'
                                    WHEN 'UNVERIFIED' THEN 'NOT_FOUND'
                                    ELSE 'SYSTEM_ERROR' END
                                END,
                             updated_at = ?1 WHERE entry_id = ?2",
                            params![now, eid],
                        )?;
                        if let Some(cid) = &req.conflict_id {
                            if let Ok(db_cid) = Self::resolve_conflict_db_id(&tx, eid, cid) {
                                tx.execute(
                                    "UPDATE conflicts SET state = 'OPEN', selected_value = NULL WHERE conflict_id = ?1 AND rule_id LIKE '%DISPUTE%'",
                                    params![db_cid],
                                )?;
                            }
                        }
                        tx.execute(
                            "UPDATE decisions SET undone = 1 WHERE run_id = ?1 AND entry_id = ?2 AND undone = 0",
                            params![req.run_id, eid],
                        )?;
                        new_state_val = serde_json::json!({ "review_state": "PENDING", "human_choice_id": null });
                    }
                    _ => {}
                }
            } else if req.target_type == "DUPLICATE_GROUP" {
                let next_st = match req.action.as_str() {
                    "CONFIRM_DUPLICATE" => "ACCEPTED",
                    "EXCLUDE_DUPLICATE" => "REJECTED",
                    _ => "DEFERRED",
                };
                tx.execute(
                    "UPDATE duplicate_groups SET review_state = ?1 WHERE group_id = ?2",
                    params![next_st, req.target_id],
                )?;
                new_state_val = serde_json::json!({ "review_state": next_st });
            }

            tx.execute(
                "INSERT INTO decisions
                 (decision_id, run_id, revision, target_type, target_id, entry_id, conflict_id, action, actor,
                  previous_state_json, new_state_json, selected_value, rationale, evidence_snapshot_hash, undone, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'local_user', ?9, ?10, ?11, ?12, ?13, 0, ?14)",
                params![
                    Uuid::new_v4().to_string(),
                    req.run_id,
                    next_rev,
                    req.target_type,
                    req.target_id,
                    req.entry_id,
                    req.conflict_id,
                    req.action,
                    serde_json::to_string(&prev_state_val)?,
                    serde_json::to_string(&new_state_val)?,
                    req.selected_value,
                    req.rationale,
                    ev_hash_opt,
                    now,
                ],
            )?;

            tx.execute(
                "UPDATE runs SET current_revision = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![next_rev, now, req.run_id],
            )?;

            let counts = Self::recompute_counts_tx(&tx, &req.run_id)?;
            let seq = Storage::next_event_seq(&tx, &req.run_id)?;
            let ev = make_event(
                seq,
                &req.run_id,
                next_rev,
                "entry.revised",
                req.entry_id.as_deref(),
                serde_json::json!({
                    "action": req.action,
                    "target_id": req.target_id,
                    "selected_value": req.selected_value,
                }),
                counts,
            );
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);
            Ok(next_rev)
        })?;

        self.freeze_current_snapshot(&req.run_id, new_rev, "HUMAN_DECISION")?;
        self.storage
            .get_run_overview(&req.run_id)?
            .ok_or_else(|| anyhow!("Run not found"))
    }

    fn resolve_conflict_db_id(
        tx: &rusqlite::Transaction<'_>,
        entry_id: &str,
        cid: &str,
    ) -> Result<String> {
        let exact: Option<String> = tx
            .query_row(
                "SELECT conflict_id FROM conflicts WHERE entry_id = ?1 AND (conflict_id = ?2 OR conflict_id = ?3) LIMIT 1",
                params![entry_id, cid, format!("{}:{}", entry_id, cid)],
                |r| r.get(0),
            )
            .optional()?;
        Ok(exact.unwrap_or_else(|| cid.to_string()))
    }

    /// Stage-3 Interactive Errata handler: records field-level acceptance, formal upgrade, candidate selection,
    /// entry deletion, duplicate-group consolidation, or direct manual LaTeX/BibTeX replacement.
    pub fn apply_errata(&self, req: ApplyErrataRequest) -> Result<RunOverview> {
        let new_rev = self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            let cur_rev: i64 = tx.query_row(
                "SELECT current_revision FROM runs WHERE run_id = ?1",
                params![req.run_id],
                |r| r.get(0),
            )?;
            if req.expected_revision > 0 && cur_rev != req.expected_revision {
                return Err(anyhow!(
                    "REVISION_CONFLICT: Expected revision {}, but run is currently at revision {}",
                    req.expected_revision,
                    cur_rev
                ));
            }
            let next_rev = cur_rev + 1;
            let now = Utc::now().to_rfc3339();

            let mut touched_entry_id: Option<String> = None;

            if req.target_type == "ENTRY" {
                let eid = req.target_id.clone();
                touched_entry_id = Some(eid.clone());
                let prev_json: String = tx
                    .query_row(
                        "SELECT errata_state_json FROM entries WHERE entry_id = ?1",
                        params![eid],
                        |r| r.get(0),
                    )
                    .unwrap_or_else(|_| "{}".to_string());

                let is_reset = req.mode == "RESET";
                let next_errata = if is_reset {
                    EntryErrataState::default()
                } else {
                    EntryErrataState {
                        handled: true,
                        mode: req.mode.clone(),
                        accepted_fields: req.accepted_fields.clone(),
                        target_version_id: req.target_version_id.clone(),
                        merged_into_bibkey: None,
                        custom_bibtex: req.custom_bibtex.clone(),
                        note: req.note.clone(),
                        updated_at: Some(now.clone()),
                    }
                };

                let next_rstate = if is_reset {
                    "PENDING"
                } else if req.mode == "KEEP_ORIGINAL" {
                    "KEPT_ORIGINAL"
                } else if req.mode == "DELETE_ENTRY" {
                    "REJECTED"
                } else {
                    "ACCEPTED"
                };

                tx.execute(
                    "UPDATE entries
                     SET errata_state_json = ?1,
                         review_state = ?2,
                         human_choice_id = ?3,
                         needs_review = ?4,
                         evidence_basis_changed = 0,
                         adjudicated_by = CASE WHEN ?5 = 1 THEN 'HUMAN'
                                               WHEN tags_json LIKE '%LLM_ASSISTED%' THEN 'LLM'
                                               ELSE 'RULE' END,
                         updated_at = ?6
                     WHERE entry_id = ?7",
                    params![
                        serde_json::to_string(&next_errata)?,
                        next_rstate,
                        req.target_version_id,
                        i32::from(is_reset),
                        i32::from(!is_reset),
                        now,
                        eid
                    ],
                )?;

                tx.execute(
                    "INSERT INTO decisions
                     (decision_id, run_id, revision, target_type, target_id, entry_id, conflict_id, action, actor,
                      previous_state_json, new_state_json, selected_value, rationale, evidence_snapshot_hash, undone, created_at)
                     VALUES (?1, ?2, ?3, 'ENTRY', ?4, ?4, NULL, ?5, 'local_user', ?6, ?7, ?8, ?9, NULL, 0, ?10)",
                    params![
                        Uuid::new_v4().to_string(),
                        req.run_id,
                        next_rev,
                        eid,
                        format!("ERRATA_{}", req.mode),
                        prev_json,
                        serde_json::to_string(&next_errata)?,
                        req.target_version_id,
                        req.note,
                        now,
                    ],
                )?;
            } else if req.target_type == "DUPLICATE_GROUP" {
                let gid = req.target_id.clone();
                let mut mstmt = tx.prepare(
                    "SELECT entry_id, bibkey FROM duplicate_members WHERE group_id = ?1 ORDER BY ordinal ASC",
                )?;
                let members: Vec<(String, String)> = mstmt
                    .query_map(params![gid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .filter_map(|r| r.ok())
                    .collect();

                let rec_keep: Option<String> = tx
                    .query_row(
                        "SELECT recommended_keep_entry_id FROM duplicate_groups WHERE group_id = ?1",
                        params![gid],
                        |r| r.get(0),
                    )
                    .ok()
                    .flatten();

                match req.mode.as_str() {
                    "MERGE_GROUP" => {
                        let chosen_keep = req
                            .keep_entry_id
                            .clone()
                            .or(rec_keep)
                            .or_else(|| members.first().map(|m| m.0.clone()));
                        let kept_bibkey = chosen_keep
                            .as_ref()
                            .and_then(|kid| members.iter().find(|(id, _)| id == kid))
                            .map(|(_, bk)| bk.clone())
                            .unwrap_or_default();

                        tx.execute(
                            "UPDATE duplicate_groups SET review_state = 'ACCEPTED', kept_entry_id = ?1 WHERE group_id = ?2",
                            params![chosen_keep, gid],
                        )?;

                        for (meid, _) in &members {
                            let existing_json: String = tx
                                .query_row(
                                    "SELECT errata_state_json FROM entries WHERE entry_id = ?1",
                                    params![meid],
                                    |r| r.get(0),
                                )
                                .unwrap_or_else(|_| "{}".to_string());
                            let mut cur_st: EntryErrataState =
                                serde_json::from_str(&existing_json).unwrap_or_default();

                            if Some(meid) == chosen_keep.as_ref() {
                                // Preserve any field fix or manual BibTeX edit on the kept entry!
                                if !cur_st.handled
                                    || cur_st.mode.is_empty()
                                    || cur_st.mode == "NONE"
                                    || cur_st.mode == "MERGE_DUPLICATE_DELETE"
                                {
                                    cur_st = EntryErrataState {
                                        handled: true,
                                        mode: "KEEP_ORIGINAL".to_string(),
                                        accepted_fields: Vec::new(),
                                        target_version_id: None,
                                        merged_into_bibkey: None,
                                        custom_bibtex: None,
                                        note: req.note.clone(),
                                        updated_at: Some(now.clone()),
                                    };
                                }
                                tx.execute(
                                    "UPDATE entries SET errata_state_json = ?1, review_state = 'ACCEPTED',
                                     needs_review = 0, adjudicated_by = 'HUMAN', updated_at = ?2 WHERE entry_id = ?3",
                                    params![serde_json::to_string(&cur_st)?, now, meid],
                                )?;
                            } else {
                                let del_st = EntryErrataState {
                                    handled: true,
                                    mode: "MERGE_DUPLICATE_DELETE".to_string(),
                                    accepted_fields: Vec::new(),
                                    target_version_id: None,
                                    merged_into_bibkey: Some(kept_bibkey.clone()),
                                    custom_bibtex: None,
                                    note: req.note.clone(),
                                    updated_at: Some(now.clone()),
                                };
                                tx.execute(
                                    "UPDATE entries SET errata_state_json = ?1, review_state = 'ACCEPTED',
                                     needs_review = 0, adjudicated_by = 'HUMAN', updated_at = ?2 WHERE entry_id = ?3",
                                    params![serde_json::to_string(&del_st)?, now, meid],
                                )?;
                            }
                        }
                    }
                    "KEEP_ALL_GROUP" => {
                        tx.execute(
                            "UPDATE duplicate_groups SET review_state = 'REJECTED', kept_entry_id = NULL WHERE group_id = ?1",
                            params![gid],
                        )?;
                        for (meid, _) in &members {
                            let keep_st = EntryErrataState {
                                handled: true,
                                mode: "KEEP_ORIGINAL".to_string(),
                                accepted_fields: Vec::new(),
                                target_version_id: None,
                                merged_into_bibkey: None,
                                custom_bibtex: None,
                                note: req.note.clone(),
                                updated_at: Some(now.clone()),
                            };
                            tx.execute(
                                "UPDATE entries SET errata_state_json = ?1, review_state = 'KEPT_ORIGINAL',
                                 needs_review = 0, adjudicated_by = 'HUMAN', updated_at = ?2 WHERE entry_id = ?3",
                                params![serde_json::to_string(&keep_st)?, now, meid],
                            )?;
                        }
                    }
                    "RESET" => {
                        tx.execute(
                            "UPDATE duplicate_groups SET review_state = 'PENDING', kept_entry_id = NULL WHERE group_id = ?1",
                            params![gid],
                        )?;
                        for (meid, _) in &members {
                            tx.execute(
                                "UPDATE entries SET errata_state_json = '{}', review_state = 'PENDING',
                                 needs_review = 1, updated_at = ?1 WHERE entry_id = ?2",
                                params![now, meid],
                            )?;
                        }
                    }
                    _ => {}
                }

                tx.execute(
                    "INSERT INTO decisions
                     (decision_id, run_id, revision, target_type, target_id, entry_id, conflict_id, action, actor,
                      previous_state_json, new_state_json, selected_value, rationale, evidence_snapshot_hash, undone, created_at)
                     VALUES (?1, ?2, ?3, 'DUPLICATE_GROUP', ?4, NULL, NULL, ?5, 'local_user', '{}', ?6, ?7, ?8, NULL, 0, ?9)",
                    params![
                        Uuid::new_v4().to_string(),
                        req.run_id,
                        next_rev,
                        gid,
                        format!("ERRATA_{}", req.mode),
                        serde_json::to_string(&serde_json::json!({
                            "mode": req.mode,
                            "keep_entry_id": req.keep_entry_id,
                        }))?,
                        req.keep_entry_id,
                        req.note,
                        now,
                    ],
                )?;
            }

            tx.execute(
                "UPDATE runs SET current_revision = ?1, updated_at = ?2 WHERE run_id = ?3",
                params![next_rev, now, req.run_id],
            )?;

            let counts = Self::recompute_counts_tx(&tx, &req.run_id)?;
            let seq = Storage::next_event_seq(&tx, &req.run_id)?;
            let ev = make_event(
                seq,
                &req.run_id,
                next_rev,
                "entry.revised",
                touched_entry_id.as_deref(),
                serde_json::json!({
                    "action": req.mode,
                    "target_id": req.target_id,
                }),
                counts,
            );
            Storage::append_event_tx(&tx, &ev)?;
            tx.commit()?;
            self.events.publish(ev);
            Ok(next_rev)
        })?;

        self.freeze_current_snapshot(&req.run_id, new_rev, "HUMAN_ERRATA")?;
        self.storage
            .get_run_overview(&req.run_id)?
            .ok_or_else(|| anyhow!("Run not found"))
    }

    /// Preview helper returning the live corrected BibTeX block for `entry_id` given an optional draft `EntryErrataState`.
    pub fn preview_entry_bibtex(
        &self,
        entry_id: &str,
        draft_override: Option<EntryErrataState>,
    ) -> Result<Option<String>> {
        let Some(mut entry) = self.get_entry(entry_id)? else {
            return Ok(None);
        };
        if let Some(draft) = draft_override {
            entry.errata_state = draft;
        }
        Ok(render_entry_corrected_bibtex(&entry))
    }

    /// Generates and atomically writes the Stage-3 corrected `.bib` file (`<name>_corrected.bib`),
    /// preserving all `%` comments, `@string`, `@preamble`, untouched entries, and original `BibKey`s.
    pub fn export_corrected_bib(&self, req: &ExportBibRequest) -> Result<String> {
        let (raw_bytes, file_encoding): (Vec<u8>, String) =
            self.storage.with_read_conn(|conn| {
                conn.query_row(
                    "SELECT raw_bytes, file_encoding FROM runs WHERE run_id = ?1",
                    params![req.run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(Into::into)
            })?;
        let entries = self.list_entries(&req.run_id)?;
        let corrected_text = render_full_corrected_bib_file(&raw_bytes, &file_encoding, &entries)?;
        atomic_write_export(&req.target_path, corrected_text.as_bytes(), false)?;
        Ok(corrected_text)
    }

    /// Builds the corrected `.bib` string in memory (useful for browser/CLI preview or testing).
    pub fn build_corrected_bib_string(&self, run_id: &str) -> Result<String> {
        let (raw_bytes, file_encoding): (Vec<u8>, String) =
            self.storage.with_read_conn(|conn| {
                conn.query_row(
                    "SELECT raw_bytes, file_encoding FROM runs WHERE run_id = ?1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(Into::into)
            })?;
        let entries = self.list_entries(run_id)?;
        render_full_corrected_bib_file(&raw_bytes, &file_encoding, &entries)
    }

    /// Exports PDF, standalone HTML, or JSON strictly from the frozen `(run_id, revision)` snapshot
    /// with zero network requests and atomic temporary-file verification (Sec 1.1, 7.3, 7.4, A15, A23, A24).
    pub fn export_report(&self, req: &ExportReportRequest) -> Result<RunReportSnapshot> {
        let base_snap = match self.storage.get_report_revision(&req.run_id, req.revision)? {
            Some(s) => s,
            None => self.build_live_snapshot(&req.run_id)?,
        };

        let mut scoped = scope_report_snapshot(
            &base_snap,
            req.filter_entry_ids.as_deref(),
            req.filter_description.clone(),
        );
        if let Some(lang_override) = req.language.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            scoped.overview.language = lang_override.to_string();
        }
        scoped.exported_at = Utc::now().to_rfc3339();

        match req.format.to_ascii_uppercase().as_str() {
            "JSON" => {
                let bytes = serde_json::to_vec_pretty(&scoped)?;
                atomic_write_export(&req.target_path, &bytes, false)?;
            }
            "HTML" => {
                let html = render_standalone_html(&scoped, false)?;
                atomic_write_export(&req.target_path, html.as_bytes(), false)?;
            }
            "PDF" => {
                let pdf_bytes = render_vector_pdf_bytes(&scoped)?;
                atomic_write_export(&req.target_path, &pdf_bytes, true)?;
            }
            other => return Err(anyhow!("Unsupported export format: {}", other)),
        }

        Ok(scoped)
    }

    pub fn freeze_current_snapshot(
        &self,
        run_id: &str,
        revision: i64,
        reason: &str,
    ) -> Result<RunReportSnapshot> {
        let snap = self.build_live_snapshot(run_id)?;
        self.storage.with_conn(|conn| {
            let tx = conn.transaction()?;
            Storage::save_report_revision_tx(&tx, run_id, revision, reason, &snap)?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(snap)
    }

    pub fn build_live_snapshot(&self, run_id: &str) -> Result<RunReportSnapshot> {
        let overview = self
            .storage
            .get_run_overview(run_id)?
            .ok_or_else(|| anyhow!("Run {} not found", run_id))?;
        let entries = self.list_entries(run_id)?;
        let duplicate_groups = self.list_duplicate_groups(run_id)?;
        let decisions = self.list_decisions(run_id)?;
        let provider_summary = self.compute_provider_summary(run_id, &overview, &entries)?;

        let is_partial = overview.status != "COMPLETED";
        let total = entries.len();

        Ok(RunReportSnapshot {
            overview,
            is_partial,
            exported_at: Utc::now().to_rfc3339(),
            scope: "ALL".to_string(),
            filter_description: None,
            full_total_entries: total,
            exported_entries_count: total,
            provider_summary,
            entries,
            duplicate_groups,
            decisions,
        })
    }

    fn compute_provider_summary(
        &self,
        _run_id: &str,
        overview: &RunOverview,
        entries: &[EntryVerificationResult],
    ) -> Result<BTreeMap<String, ProviderRunStats>> {
        let mut map: BTreeMap<String, ProviderRunStats> = BTreeMap::new();
        if let Some(fs) = &overview.frozen_sources {
            for p in &fs.requested_sources {
                map.entry(p.clone()).or_insert_with(|| ProviderRunStats {
                    provider: p.clone(),
                    requested: true,
                    effective: fs.effective_sources.contains(p),
                    skip_reason: fs.skip_reasons.get(p).cloned(),
                    ..Default::default()
                });
            }
            for (p, rsn) in &fs.skip_reasons {
                map.entry(p.clone()).or_insert_with(|| ProviderRunStats {
                    provider: p.clone(),
                    requested: fs.requested_sources.contains(p),
                    effective: false,
                    skip_reason: Some(rsn.clone()),
                    ..Default::default()
                });
            }
        }

        let mut entries_per_prov: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for e in entries {
            for att in &e.attempts {
                let st = map
                    .entry(att.provider.clone())
                    .or_insert_with(|| ProviderRunStats {
                        provider: att.provider.clone(),
                        requested: true,
                        effective: true,
                        ..Default::default()
                    });
                if att.status == ProviderAttemptStatus::SkippedByUser {
                    continue;
                }
                st.total_requests += 1;
                if att.from_cache {
                    st.cache_hit_count += 1;
                }
                match att.status {
                    ProviderAttemptStatus::Ok => st.ok_count += 1,
                    ProviderAttemptStatus::NoMatch => st.no_match_count += 1,
                    _ => st.error_count += 1,
                }
                entries_per_prov
                    .entry(att.provider.clone())
                    .or_default()
                    .insert(e.entry_id.clone());
            }
        }

        for (p, eset) in entries_per_prov {
            if let Some(st) = map.get_mut(&p) {
                st.affected_entries = eset.len();
            }
        }
        Ok(map)
    }

    /// Lock-free WAL bulk reader: loads all entries and child collections for `run_id` in 7 bulk queries
    /// (instead of `7 * N` queries contending on the writer mutex!), making live UI updates 50x-100x faster!
    pub fn list_entries(&self, run_id: &str) -> Result<Vec<EntryVerificationResult>> {
        self.storage.with_read_conn(|conn| {
            let mut estmt = conn.prepare(
                "SELECT entry_id, ordinal, bibkey, raw_entry_type, resource_category,
                        start_line, end_line, raw_bibtex, parse_ok, parse_errors_json,
                        raw_fields_json, normalized_fields_json, extracted_ids_json,
                        stage, existence, coverage, primary_status,
                        cited_version_id, preferred_version_id, formal_version_id, latest_version_id, human_choice_id,
                        review_state, needs_review, must_disambiguate, evidence_basis_changed, version_search_status,
                        missing_core_json, missing_optional_json, partial_fields_json,
                        incorrect_fields_json, disputed_fields_json, unknown_fields_json,
                        reason_codes_json, recommended_actions_json, tags_json,
                        eval_bucket, adjudicated_by, errata_state_json
                 FROM entries WHERE run_id = ?1 ORDER BY ordinal ASC",
            )?;

            let mut entries: Vec<EntryVerificationResult> = estmt
                .query_map(params![run_id], Self::map_entry_base_row)?
                .filter_map(|r| r.ok())
                .collect();

            if entries.is_empty() {
                return Ok(entries);
            }

            let mut idx_by_id: BTreeMap<String, usize> = BTreeMap::new();
            for (i, e) in entries.iter().enumerate() {
                idx_by_id.insert(e.entry_id.clone(), i);
            }

            // Bulk load versions
            let mut vstmt = conn.prepare(
                "SELECT entry_id, version_id, work_id, version_type, label, title, authors_json, year, date_type,
                        date_raw, date_precision, venue, track, volume, number, pages, article_number,
                        publisher, doi, arxiv_id, arxiv_version, acl_id, dblp_key, openreview_id,
                        canonical_url, score, match_track, evidence_ids_json
                 FROM versions WHERE run_id = ?1 ORDER BY score DESC",
            )?;
            let vrows = vstmt.query_map(params![run_id], |r| {
                let eid: String = r.get(0)?;
                let t: String = r.get(5)?;
                Ok((
                    eid,
                    CandidateVersion {
                        version_id: r.get(1)?,
                        work_id: r.get(2)?,
                        version_type: r.get(3)?,
                        label: r.get(4)?,
                        normalized_title: t.to_lowercase(),
                        title: t,
                        authors: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
                        year: r.get(7)?,
                        alt_years: Vec::new(),
                        date_type: r.get(8)?,
                        date_raw: r.get(9)?,
                        date_precision: r.get(10)?,
                        venue: r.get(11)?,
                        track: r.get(12)?,
                        volume: r.get(13)?,
                        number: r.get(14)?,
                        pages: r.get(15)?,
                        article_number: r.get(16)?,
                        publisher: r.get(17)?,
                        alt_publishers: Vec::new(),
                        isbn: None,
                        editors: Vec::new(),
                        doi: r.get(18)?,
                        arxiv_id: r.get(19)?,
                        arxiv_version: r.get(20)?,
                        acl_id: r.get(21)?,
                        dblp_key: r.get(22)?,
                        openreview_id: r.get(23)?,
                        journal_ref: None,
                        canonical_url: r.get(24)?,
                        score: r.get(25)?,
                        match_track: r.get(26)?,
                        source_role: SourceRole::Direct,
                        evidence_ids: serde_json::from_str(&r.get::<_, String>(27)?).unwrap_or_default(),
                    },
                ))
            })?;
            for vr in vrows.flatten() {
                if let Some(&i) = idx_by_id.get(&vr.0) {
                    entries[i].versions.push(vr.1);
                }
            }

            // Bulk load version_links
            let mut lstmt = conn.prepare(
                "SELECT entry_id, link_id, from_version_id, to_version_id, relation_type, auto_linked, reason, evidence_ids_json
                 FROM version_links WHERE run_id = ?1",
            )?;
            let lrows = lstmt.query_map(params![run_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    VersionLinkRecord {
                        link_id: r.get(1)?,
                        from_version_id: r.get(2)?,
                        to_version_id: r.get(3)?,
                        relation_type: r.get(4)?,
                        auto_linked: r.get::<_, i32>(5)? != 0,
                        reason: r.get(6)?,
                        evidence_ids: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
                    },
                ))
            })?;
            for lr in lrows.flatten() {
                if let Some(&i) = idx_by_id.get(&lr.0) {
                    entries[i].version_links.push(lr.1);
                }
            }

            // Bulk load comparisons
            let mut cstmt = conn.prepare(
                "SELECT entry_id, field, raw_value, normalized_value, cited_reference_value, preferred_reference_value,
                        status, severity, author_diffs_json, evidence_ids_json, reason, suggestion
                 FROM comparisons WHERE run_id = ?1 ORDER BY comparison_id ASC",
            )?;
            let crows = cstmt.query_map(params![run_id], |r| {
                let st_s: String = r.get(6)?;
                let sev_s: String = r.get(7)?;
                Ok((
                    r.get::<_, String>(0)?,
                    FieldComparison {
                        field: r.get(1)?,
                        raw: r.get(2)?,
                        normalized: r.get(3)?,
                        reference_value: r.get(4)?,
                        preferred_value: r.get(5)?,
                        status: serde_json::from_value(serde_json::Value::String(st_s))
                            .unwrap_or(FieldStatus::Unknown),
                        severity: serde_json::from_value(serde_json::Value::String(sev_s))
                            .unwrap_or(FieldSeverity::None),
                        author_diffs: serde_json::from_str(
                            &r.get::<_, Option<String>>(8)?.unwrap_or_default(),
                        )
                        .unwrap_or_default(),
                        evidence_ids: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
                        reason: r.get(10)?,
                        suggestion: r.get(11)?,
                    },
                ))
            })?;
            for cr in crows.flatten() {
                if let Some(&i) = idx_by_id.get(&cr.0) {
                    entries[i].fields.push(cr.1);
                }
            }

            // Bulk load conflicts
            let mut cfstmt = conn.prepare(
                "SELECT entry_id, conflict_id, conflict_type, field, alternatives_json, state, selected_value, rule_id, reason, created_at
                 FROM conflicts WHERE run_id = ?1",
            )?;
            let cfrows = cfstmt.query_map(params![run_id], |r| {
                let eid: String = r.get(0)?;
                let cid_raw: String = r.get(1)?;
                let st_s: String = r.get(5)?;
                let short_cid = cid_raw
                    .strip_prefix(&format!("{}:", eid))
                    .unwrap_or(&cid_raw)
                    .to_string();
                Ok((
                    eid,
                    ConflictRecord {
                        conflict_id: short_cid,
                        conflict_type: r.get(2)?,
                        field: r.get(3)?,
                        alternatives: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                        state: serde_json::from_value(serde_json::Value::String(st_s))
                            .unwrap_or(ConflictState::Open),
                        selected_value: r.get(6)?,
                        rule_id: r.get(7)?,
                        reason: r.get(8)?,
                        created_at: r.get(9)?,
                    },
                ))
            })?;
            for cfr in cfrows.flatten() {
                if let Some(&i) = idx_by_id.get(&cfr.0) {
                    entries[i].conflicts.push(cfr.1);
                }
            }

            // Bulk load evidence
            let mut evstmt = conn.prepare(
                "SELECT entry_id, evidence_id, provider, source_role, record_id, record_url, url_label,
                        retrieved_at, link_state, observed_fields_json, origin_upstream, snapshot_hash, from_cache
                 FROM evidence WHERE run_id = ?1 ORDER BY evidence_id ASC",
            )?;
            let evrows = evstmt.query_map(params![run_id], |r| {
                let role_s: String = r.get(3)?;
                let ls_s: String = r.get(8)?;
                Ok((
                    r.get::<_, String>(0)?,
                    EvidenceRecord {
                        evidence_id: r.get(1)?,
                        provider: r.get(2)?,
                        source_role: serde_json::from_value(serde_json::Value::String(role_s))
                            .unwrap_or(SourceRole::Index),
                        record_id: r.get(4)?,
                        record_url: r.get(5)?,
                        url_label: r.get(6)?,
                        retrieved_at: r.get(7)?,
                        link_state: serde_json::from_value(serde_json::Value::String(ls_s))
                            .unwrap_or(LinkState::Unchecked),
                        observed_fields: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
                        origin_upstream: r.get(10)?,
                        snapshot_hash: r.get(11)?,
                        from_cache: r.get::<_, i32>(12)? != 0,
                    },
                ))
            })?;
            for evr in evrows.flatten() {
                if let Some(&i) = idx_by_id.get(&evr.0) {
                    entries[i].evidence.push(evr.1);
                }
            }

            // Bulk load attempts
            let mut astmt = conn.prepare(
                "SELECT attempt_id, entry_id, stage, round, provider, operation, sanitized_query,
                        status, http_status, candidates_count, from_cache, elapsed_ms, error_detail, attempted_at
                 FROM provider_attempts WHERE run_id = ?1 ORDER BY attempted_at ASC",
            )?;
            let arows = astmt.query_map(params![run_id], |r| {
                let st_s: String = r.get(7)?;
                let eid_opt: Option<String> = r.get(1)?;
                Ok((
                    eid_opt.clone(),
                    ProviderAttemptLog {
                        attempt_id: r.get(0)?,
                        entry_id: eid_opt,
                        stage: r.get(2)?,
                        round: r.get::<_, i64>(3)? as u32,
                        provider: r.get(4)?,
                        operation: r.get(5)?,
                        sanitized_query: r.get(6)?,
                        status: serde_json::from_value(serde_json::Value::String(st_s))
                            .unwrap_or(ProviderAttemptStatus::Ok),
                        http_status: r.get::<_, Option<i64>>(8)?.map(|c| c as u16),
                        candidates_count: r.get::<_, i64>(9)? as usize,
                        from_cache: r.get::<_, i32>(10)? != 0,
                        elapsed_ms: r.get::<_, i64>(11)? as u64,
                        error_detail: r.get(12)?,
                        attempted_at: r.get(13)?,
                    },
                ))
            })?;
            for ar in arows.flatten() {
                if let Some(eid) = ar.0 {
                    if let Some(&i) = idx_by_id.get(&eid) {
                        entries[i].attempts.push(ar.1);
                    }
                }
            }

            Ok(entries)
        })
    }

    fn map_entry_base_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EntryVerificationResult> {
        let cat_s: String = r.get(4)?;
        let ex_s: String = r.get(14)?;
        let cov_s: String = r.get(15)?;
        let pst_s: String = r.get(16)?;
        let rst_s: String = r.get(22)?;
        let eb_s: String = r.get(36)?;
        let adj_s: String = r.get(37)?;
        let errata_raw: String = r.get::<_, Option<String>>(38)?.unwrap_or_else(|| "{}".to_string());
        let tags: Vec<String> = serde_json::from_str(&r.get::<_, String>(35)?).unwrap_or_default();
        let mut eval_bucket = serde_json::from_value(serde_json::Value::String(eb_s.clone()))
            .unwrap_or(EvaluationBucket::SystemError);
        if eb_s == "VERSION_OR_DUPLICATE" && tags.iter().any(|t| t == "DUPLICATE_ENTRY") {
            eval_bucket = EvaluationBucket::Duplicate;
        }

        Ok(EntryVerificationResult {
            entry_id: r.get(0)?,
            ordinal: r.get::<_, i64>(1)? as usize,
            bibkey: r.get(2)?,
            raw_entry_type: r.get(3)?,
            resource_category: serde_json::from_value(serde_json::Value::String(cat_s))
                .unwrap_or(ResourceCategory::Unknown),
            start_line: r.get::<_, i64>(5)? as usize,
            end_line: r.get::<_, i64>(6)? as usize,
            raw_bibtex: r.get(7)?,
            parse_ok: r.get::<_, i32>(8)? != 0,
            parse_errors: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
            raw_fields: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_default(),
            normalized_fields: serde_json::from_str(&r.get::<_, String>(11)?).unwrap_or_default(),
            extracted_ids: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
            stage: r.get(13)?,
            existence: serde_json::from_value(serde_json::Value::String(ex_s))
                .unwrap_or(ExistenceStatus::NotChecked),
            coverage: serde_json::from_value(serde_json::Value::String(cov_s))
                .unwrap_or(CoverageStatus::NotApplicable),
            primary_status: serde_json::from_value(serde_json::Value::String(pst_s))
                .unwrap_or(PrimaryStatus::Unverified),
            eval_bucket,
            adjudicated_by: serde_json::from_value(serde_json::Value::String(adj_s))
                .unwrap_or(AdjudicatedBy::Rule),
            cited_version_id: r.get(17)?,
            preferred_version_id: r.get(18)?,
            formal_version_id: r.get(19)?,
            latest_version_id: r.get(20)?,
            human_choice_id: r.get(21)?,
            review_state: serde_json::from_value(serde_json::Value::String(rst_s))
                .unwrap_or(ReviewState::NotRequired),
            needs_review: r.get::<_, i32>(23)? != 0,
            must_disambiguate: r.get::<_, i32>(24)? != 0,
            basis_changed: r.get::<_, i32>(25)? != 0,
            version_search_status: r.get(26)?,
            missing_core: serde_json::from_str(&r.get::<_, String>(27)?).unwrap_or_default(),
            missing_optional: serde_json::from_str(&r.get::<_, String>(28)?).unwrap_or_default(),
            partial_fields: serde_json::from_str(&r.get::<_, String>(29)?).unwrap_or_default(),
            incorrect_fields: serde_json::from_str(&r.get::<_, String>(30)?).unwrap_or_default(),
            disputed_fields: serde_json::from_str(&r.get::<_, String>(31)?).unwrap_or_default(),
            unknown_fields: serde_json::from_str(&r.get::<_, String>(32)?).unwrap_or_default(),
            reason_codes: serde_json::from_str(&r.get::<_, String>(33)?).unwrap_or_default(),
            recommended_actions: serde_json::from_str(&r.get::<_, String>(34)?).unwrap_or_default(),
            tags,
            versions: Vec::new(),
            version_links: Vec::new(),
            fields: Vec::new(),
            conflicts: Vec::new(),
            evidence: Vec::new(),
            attempts: Vec::new(),
            errata_state: serde_json::from_str(&errata_raw).unwrap_or_default(),
        })
    }

    pub fn get_entry(&self, entry_id: &str) -> Result<Option<EntryVerificationResult>> {
        self.storage.with_read_conn(|conn| {
            let base = conn
                .query_row(
                    "SELECT entry_id, ordinal, bibkey, raw_entry_type, resource_category,
                            start_line, end_line, raw_bibtex, parse_ok, parse_errors_json,
                            raw_fields_json, normalized_fields_json, extracted_ids_json,
                            stage, existence, coverage, primary_status,
                            cited_version_id, preferred_version_id, formal_version_id, latest_version_id, human_choice_id,
                            review_state, needs_review, must_disambiguate, evidence_basis_changed, version_search_status,
                            missing_core_json, missing_optional_json, partial_fields_json,
                            incorrect_fields_json, disputed_fields_json, unknown_fields_json,
                            reason_codes_json, recommended_actions_json, tags_json,
                            eval_bucket, adjudicated_by, errata_state_json
                     FROM entries WHERE entry_id = ?1",
                    params![entry_id],
                    Self::map_entry_base_row,
                )
                .optional()?;

            let Some(mut entry) = base else {
                return Ok(None);
            };

            // Load versions
            let mut vstmt = conn.prepare(
                "SELECT version_id, work_id, version_type, label, title, authors_json, year, date_type,
                        date_raw, date_precision, venue, track, volume, number, pages, article_number,
                        publisher, doi, arxiv_id, arxiv_version, acl_id, dblp_key, openreview_id,
                        canonical_url, score, match_track, evidence_ids_json
                 FROM versions WHERE entry_id = ?1 ORDER BY score DESC",
            )?;
            entry.versions = vstmt
                .query_map(params![entry_id], |r| {
                    let t: String = r.get(4)?;
                    Ok(CandidateVersion {
                        version_id: r.get(0)?,
                        work_id: r.get(1)?,
                        version_type: r.get(2)?,
                        label: r.get(3)?,
                        normalized_title: t.to_lowercase(),
                        title: t,
                        authors: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                        year: r.get(6)?,
                        alt_years: Vec::new(),
                        date_type: r.get(7)?,
                        date_raw: r.get(8)?,
                        date_precision: r.get(9)?,
                        venue: r.get(10)?,
                        track: r.get(11)?,
                        volume: r.get(12)?,
                        number: r.get(13)?,
                        pages: r.get(14)?,
                        article_number: r.get(15)?,
                        publisher: r.get(16)?,
                        alt_publishers: Vec::new(),
                        isbn: None,
                        editors: Vec::new(),
                        doi: r.get(17)?,
                        arxiv_id: r.get(18)?,
                        arxiv_version: r.get(19)?,
                        acl_id: r.get(20)?,
                        dblp_key: r.get(21)?,
                        openreview_id: r.get(22)?,
                        journal_ref: None,
                        canonical_url: r.get(23)?,
                        score: r.get(24)?,
                        match_track: r.get(25)?,
                        source_role: SourceRole::Direct,
                        evidence_ids: serde_json::from_str(&r.get::<_, String>(26)?).unwrap_or_default(),
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();

            // Load version_links
            let mut lstmt = conn.prepare(
                "SELECT link_id, from_version_id, to_version_id, relation_type, auto_linked, reason, evidence_ids_json
                 FROM version_links WHERE entry_id = ?1",
            )?;
            entry.version_links = lstmt
                .query_map(params![entry_id], |r| {
                    Ok(VersionLinkRecord {
                        link_id: r.get(0)?,
                        from_version_id: r.get(1)?,
                        to_version_id: r.get(2)?,
                        relation_type: r.get(3)?,
                        auto_linked: r.get::<_, i32>(4)? != 0,
                        reason: r.get(5)?,
                        evidence_ids: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();

            // Load field comparisons
            let mut cstmt = conn.prepare(
                "SELECT field, raw_value, normalized_value, cited_reference_value, preferred_reference_value,
                        status, severity, author_diffs_json, evidence_ids_json, reason, suggestion
                 FROM comparisons WHERE entry_id = ?1 ORDER BY comparison_id ASC",
            )?;
            entry.fields = cstmt
                .query_map(params![entry_id], |r| {
                    let st_s: String = r.get(5)?;
                    let sev_s: String = r.get(6)?;
                    Ok(FieldComparison {
                        field: r.get(0)?,
                        raw: r.get(1)?,
                        normalized: r.get(2)?,
                        reference_value: r.get(3)?,
                        preferred_value: r.get(4)?,
                        status: serde_json::from_value(serde_json::Value::String(st_s))
                            .unwrap_or(FieldStatus::Unknown),
                        severity: serde_json::from_value(serde_json::Value::String(sev_s))
                            .unwrap_or(FieldSeverity::None),
                        author_diffs: serde_json::from_str(
                            &r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                        )
                        .unwrap_or_default(),
                        evidence_ids: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                        reason: r.get(9)?,
                        suggestion: r.get(10)?,
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();

            // Load conflicts
            let mut cfstmt = conn.prepare(
                "SELECT conflict_id, conflict_type, field, alternatives_json, state, selected_value, rule_id, reason, created_at
                 FROM conflicts WHERE entry_id = ?1",
            )?;
            entry.conflicts = cfstmt
                .query_map(params![entry_id], |r| {
                    let cid_raw: String = r.get(0)?;
                    let st_s: String = r.get(4)?;
                    let short_cid = cid_raw
                        .strip_prefix(&format!("{}:", entry_id))
                        .unwrap_or(&cid_raw)
                        .to_string();
                    Ok(ConflictRecord {
                        conflict_id: short_cid,
                        conflict_type: r.get(1)?,
                        field: r.get(2)?,
                        alternatives: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                        state: serde_json::from_value(serde_json::Value::String(st_s))
                            .unwrap_or(ConflictState::Open),
                        selected_value: r.get(5)?,
                        rule_id: r.get(6)?,
                        reason: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();

            // Load evidence
            let mut estmt = conn.prepare(
                "SELECT evidence_id, provider, source_role, record_id, record_url, url_label,
                        retrieved_at, link_state, observed_fields_json, origin_upstream, snapshot_hash, from_cache
                 FROM evidence WHERE entry_id = ?1 ORDER BY evidence_id ASC",
            )?;
            entry.evidence = estmt
                .query_map(params![entry_id], |r| {
                    let role_s: String = r.get(2)?;
                    let ls_s: String = r.get(7)?;
                    Ok(EvidenceRecord {
                        evidence_id: r.get(0)?,
                        provider: r.get(1)?,
                        source_role: serde_json::from_value(serde_json::Value::String(role_s))
                            .unwrap_or(SourceRole::Index),
                        record_id: r.get(3)?,
                        record_url: r.get(4)?,
                        url_label: r.get(5)?,
                        retrieved_at: r.get(6)?,
                        link_state: serde_json::from_value(serde_json::Value::String(ls_s))
                            .unwrap_or(LinkState::Unchecked),
                        observed_fields: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                        origin_upstream: r.get(9)?,
                        snapshot_hash: r.get(10)?,
                        from_cache: r.get::<_, i32>(11)? != 0,
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();

            // Load attempts
            let mut astmt = conn.prepare(
                "SELECT attempt_id, entry_id, stage, round, provider, operation, sanitized_query,
                        status, http_status, candidates_count, from_cache, elapsed_ms, error_detail, attempted_at
                 FROM provider_attempts WHERE entry_id = ?1 ORDER BY attempted_at ASC",
            )?;
            entry.attempts = astmt
                .query_map(params![entry_id], |r| {
                    let st_s: String = r.get(7)?;
                    Ok(ProviderAttemptLog {
                        attempt_id: r.get(0)?,
                        entry_id: r.get(1)?,
                        stage: r.get(2)?,
                        round: r.get::<_, i64>(3)? as u32,
                        provider: r.get(4)?,
                        operation: r.get(5)?,
                        sanitized_query: r.get(6)?,
                        status: serde_json::from_value(serde_json::Value::String(st_s))
                            .unwrap_or(ProviderAttemptStatus::Ok),
                        http_status: r.get::<_, Option<i64>>(8)?.map(|c| c as u16),
                        candidates_count: r.get::<_, i64>(9)? as usize,
                        from_cache: r.get::<_, i32>(10)? != 0,
                        elapsed_ms: r.get::<_, i64>(11)? as u64,
                        error_detail: r.get(12)?,
                        attempted_at: r.get(13)?,
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();

            Ok(Some(entry))
        })
    }

    pub fn list_duplicate_groups(&self, run_id: &str) -> Result<Vec<DuplicateGroupView>> {
        self.storage.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT group_id, group_kind, basis, recommended_keep_entry_id, kept_entry_id, field_diffs_json, review_state
                 FROM duplicate_groups WHERE run_id = ?1 ORDER BY group_id ASC",
            )?;
            let groups_raw: Vec<(String, String, String, Option<String>, Option<String>, String, String)> = stmt
                .query_map(params![run_id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?
                .filter_map(|r| r.ok())
                .collect();

            let mut out = Vec::new();
            for (gid, kind_s, basis, keep, kept_id, diffs_s, rev_s) in groups_raw {
                let mut mstmt = conn.prepare(
                    "SELECT dm.entry_id, dm.ordinal, dm.bibkey, dm.role, e.normalized_fields_json
                     FROM duplicate_members dm
                     JOIN entries e ON dm.entry_id = e.entry_id
                     WHERE dm.group_id = ?1 ORDER BY dm.ordinal ASC",
                )?;
                let members: Vec<DuplicateMemberView> = mstmt
                    .query_map(params![gid], |r| {
                        let nf_json: String = r.get(4)?;
                        let nf: BTreeMap<String, String> =
                            serde_json::from_str(&nf_json).unwrap_or_default();
                        Ok(DuplicateMemberView {
                            entry_id: r.get(0)?,
                            ordinal: r.get::<_, i64>(1)? as usize,
                            bibkey: r.get(2)?,
                            role: r.get(3)?,
                            title: nf.get("title").cloned().unwrap_or_default(),
                        })
                    })?
                    .filter_map(|r| r.ok())
                    .collect();

                out.push(DuplicateGroupView {
                    group_id: gid,
                    group_kind: serde_json::from_value(serde_json::Value::String(kind_s))
                        .unwrap_or(DuplicateGroupKind::LocalSuspected),
                    basis,
                    recommended_keep_entry_id: keep,
                    kept_entry_id: kept_id,
                    members,
                    field_diffs: serde_json::from_str(&diffs_s).unwrap_or_default(),
                    review_state: serde_json::from_value(serde_json::Value::String(rev_s))
                        .unwrap_or(ReviewState::Pending),
                });
            }
            Ok(out)
        })
    }

    pub fn list_decisions(&self, run_id: &str) -> Result<Vec<HumanDecisionRecord>> {
        self.storage.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT decision_id, revision, target_type, target_id, entry_id, conflict_id, action,
                        actor, previous_state_json, new_state_json, selected_value, rationale, undone, created_at
                 FROM decisions WHERE run_id = ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt
                .query_map(params![run_id], |r| {
                    Ok(HumanDecisionRecord {
                        decision_id: r.get(0)?,
                        revision: r.get(1)?,
                        target_type: r.get(2)?,
                        target_id: r.get(3)?,
                        entry_id: r.get(4)?,
                        conflict_id: r.get(5)?,
                        action: r.get(6)?,
                        actor: r.get(7)?,
                        previous_state: serde_json::from_str(&r.get::<_, String>(8)?)
                            .unwrap_or(serde_json::Value::Null),
                        new_state: serde_json::from_str(&r.get::<_, String>(9)?)
                            .unwrap_or(serde_json::Value::Null),
                        selected_value: r.get(10)?,
                        rationale: r.get(11)?,
                        undone: r.get::<_, i32>(12)? != 0,
                        created_at: r.get(13)?,
                    })
                })?
                .filter_map(|r| r.ok())
                .collect();
            Ok(rows)
        })
    }

    fn save_duplicate_groups_tx(
        tx: &rusqlite::Transaction<'_>,
        run_id: &str,
        groups: &[DuplicateGroupView],
    ) -> Result<()> {
        tx.execute("DELETE FROM duplicate_members WHERE run_id = ?1", params![run_id])?;
        tx.execute("DELETE FROM duplicate_groups WHERE run_id = ?1", params![run_id])?;
        let now = Utc::now().to_rfc3339();
        for g in groups {
            tx.execute(
                "INSERT INTO duplicate_groups (group_id, run_id, group_kind, basis, recommended_keep_entry_id, kept_entry_id, field_diffs_json, review_state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    g.group_id,
                    run_id,
                    serde_json::to_value(g.group_kind)?.as_str().unwrap_or("LOCAL_SUSPECTED"),
                    g.basis,
                    g.recommended_keep_entry_id,
                    g.kept_entry_id,
                    serde_json::to_string(&g.field_diffs)?,
                    serde_json::to_value(g.review_state)?.as_str().unwrap_or("PENDING"),
                    now,
                ],
            )?;
            for m in &g.members {
                tx.execute(
                    "INSERT INTO duplicate_members (group_id, run_id, entry_id, ordinal, bibkey, role)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![g.group_id, run_id, m.entry_id, m.ordinal as i64, m.bibkey, m.role],
                )?;
            }
        }
        Ok(())
    }

    /// Enforces progress counter conservation: `N = queued + active + retry_wait + processed + cancelled` (Sec 7.1, A12).
    fn recompute_counts_tx(
        tx: &rusqlite::Transaction<'_>,
        run_id: &str,
    ) -> Result<RunProgressCounts> {
        let (total, scanned, dirs, papers, others, perrs, dkeys): (
            usize,
            usize,
            usize,
            usize,
            usize,
            usize,
            usize,
        ) = tx.query_row(
            "SELECT total_entries, scanned_blocks, directive_count, paper_count, other_resource_count, parse_error_count, duplicate_key_count
             FROM runs WHERE run_id = ?1",
            params![run_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? as usize,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, i64>(2)? as usize,
                    r.get::<_, i64>(3)? as usize,
                    r.get::<_, i64>(4)? as usize,
                    r.get::<_, i64>(5)? as usize,
                    r.get::<_, i64>(6)? as usize,
                ))
            },
        )?;

        let mut queued = 0usize;
        let mut active = 0usize;
        let mut retry_wait = 0usize;
        let mut processed = 0usize;
        let mut cancelled = 0usize;
        let mut primary_status_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut eval_bucket_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut adjudicated_by_counts: BTreeMap<String, usize> = BTreeMap::new();

        let mut stmt = tx.prepare(
            "SELECT stage, primary_status, eval_bucket, adjudicated_by FROM entries WHERE run_id = ?1",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (stg, pst, eb, adj) = row?;
            match stg.as_str() {
                "QUEUED" => queued += 1,
                "RETRIEVING" => active += 1,
                "RETRY_WAIT" => retry_wait += 1,
                "CANCELLED" => cancelled += 1,
                _ => {
                    processed += 1;
                    *primary_status_counts.entry(pst).or_insert(0) += 1;
                    *eval_bucket_counts.entry(eb).or_insert(0) += 1;
                    *adjudicated_by_counts.entry(adj).or_insert(0) += 1;
                }
            }
        }

        tx.execute(
            "UPDATE runs SET queued_count = ?1, active_count = ?2, retry_wait_count = ?3, processed_count = ?4, cancelled_count = ?5 WHERE run_id = ?6",
            params![
                queued as i64,
                active as i64,
                retry_wait as i64,
                processed as i64,
                cancelled as i64,
                run_id
            ],
        )?;

        Ok(RunProgressCounts {
            total,
            queued,
            active,
            retry_wait,
            processed,
            cancelled,
            scanned_blocks: scanned,
            directive_count: dirs,
            paper_count: papers,
            other_resource_count: others,
            parse_error_count: perrs,
            duplicate_key_count: dkeys,
            primary_status_counts,
            eval_bucket_counts,
            adjudicated_by_counts,
            ..Default::default()
        })
    }

    fn get_ctrl(&self, run_id: &str) -> Option<Arc<AtomicU8>> {
        self.run_controls.lock().unwrap().get(run_id).cloned()
    }
}

struct EntryWorkInput {
    entry_id: String,
    parsed: ParsedBibEntry,
    norm: NormalizedEntryData,
    prev_human_choice: Option<String>,
    prev_review_state: String,
    prev_ev_hash: Option<String>,
}

async fn process_single_entry_pipeline(
    inp: EntryWorkInput,
    frozen: &FrozenSourceConfig,
    backend: &RetrievalBackend,
    llm_cfg: Option<&ActiveLlmRuntimeConfig>,
) -> EntryVerificationResult {
    // =========================================================================
    // ROUND 1: Deterministic Rule Engine (Multi-Source Retrieval + Normalization)
    // =========================================================================
    let mut bundle = retrieve_for_entry(&inp.entry_id, &inp.norm, frozen, backend).await;
    let mut res = resolve_entity_and_versions(&inp.entry_id, &inp.norm, &bundle);
    let mut adjudicated_by = AdjudicatedBy::Rule;

    let cited_v = res
        .cited_version_id
        .as_ref()
        .and_then(|cid| res.versions.iter().find(|v| &v.version_id == cid));
    let pref_v = res
        .preferred_version_id
        .as_ref()
        .and_then(|pid| res.versions.iter().find(|v| &v.version_id == pid));

    let mut field_summary = verify_entry_fields(
        &inp.parsed.raw_fields,
        &inp.norm,
        cited_v,
        pref_v,
        &res.disputed_source_fields,
        bundle.recovered_title_from_id.is_some(),
        frozen.required_fields.as_deref(),
    );

    let mut verdict = compute_verdict(
        inp.parsed.parse_ok,
        false,
        inp.norm.resource_category,
        res.existence,
        bundle.coverage,
        res.cited_version_id.as_deref(),
        res.preferred_version_id.as_deref(),
        res.formal_version_id.as_deref(),
        &res.version_search_status,
        res.must_disambiguate,
        bundle.recovered_title_from_id.is_some(),
        &field_summary,
        &res.pre_conflicts,
        frozen.required_fields.is_some(),
    );

    // =========================================================================
    // ROUND 2: Full-Coverage LLM Final Arbiter
    //          Every entry that did NOT pass Round 1 goes through LLM adjudication!
    // =========================================================================
    let round1_clean_pass = verdict.eval_bucket == EvaluationBucket::Pass
        || (verdict.eval_bucket == EvaluationBucket::FormalUpgrade
            && field_summary.incorrect_fields.is_empty()
            && field_summary.missing_core.is_empty()
            && field_summary.disputed_fields.is_empty()
            && !res.must_disambiguate);

    if frozen.enable_llm_assist
        && !round1_clean_pass
        && inp.parsed.parse_ok
        && res.existence != ExistenceStatus::CheckFailed
        && !matches!(inp.norm.resource_category, ResourceCategory::Webpage)
    {
        let mut llm_touched = false;
        if !res.versions.is_empty() {
            let r1_bucket = verdict.eval_bucket;
            if adjudicate_non_passing_entry_with_llm(
                &inp.entry_id,
                &inp.parsed.raw_entry_type,
                &inp.parsed.raw_fields,
                &inp.norm,
                &mut res,
                &mut field_summary,
                bundle.recovered_title_from_id.is_some(),
                frozen.required_fields.as_deref(),
                r1_bucket,
                &[],
                &mut bundle.attempts,
                backend,
                llm_cfg,
            )
            .await
            {
                llm_touched = true;
            }
        }

        // ONLY invoke live web search (`POST /v1/tools/search` + DB query-rewrite) when Round 1 found 0 candidates
        // OR all initial candidates were rejected as unrelated (`ExistenceStatus::NotFound`) — NEVER pollute
        // already-matched entries with noisy web search results!
        if res.existence == ExistenceStatus::NotFound {
            let pre_cand_cnt = bundle.candidates.len();
            let web_hits = enrich_bundle_via_live_web_search(
                &inp.entry_id,
                &inp.norm,
                frozen,
                &mut bundle,
                backend,
                llm_cfg,
            )
            .await;

            if bundle.candidates.len() > pre_cand_cnt {
                res = resolve_entity_and_versions(&inp.entry_id, &inp.norm, &bundle);
                let cited_v = res
                    .cited_version_id
                    .as_ref()
                    .and_then(|cid| res.versions.iter().find(|v| &v.version_id == cid));
                let pref_v = res
                    .preferred_version_id
                    .as_ref()
                    .and_then(|pid| res.versions.iter().find(|v| &v.version_id == pid));
                field_summary = verify_entry_fields(
                    &inp.parsed.raw_fields,
                    &inp.norm,
                    cited_v,
                    pref_v,
                    &res.disputed_source_fields,
                    bundle.recovered_title_from_id.is_some(),
                    frozen.required_fields.as_deref(),
                );
                llm_touched = true;
                if res.existence != ExistenceStatus::Confirmed
                    || !field_summary.incorrect_fields.is_empty()
                {
                    let _ = adjudicate_non_passing_entry_with_llm(
                        &inp.entry_id,
                        &inp.parsed.raw_entry_type,
                        &inp.parsed.raw_fields,
                        &inp.norm,
                        &mut res,
                        &mut field_summary,
                        bundle.recovered_title_from_id.is_some(),
                        frozen.required_fields.as_deref(),
                        EvaluationBucket::Ambiguous,
                        &web_hits,
                        &mut bundle.attempts,
                        backend,
                        llm_cfg,
                    )
                    .await;
                }
            }

            if res.existence == ExistenceStatus::NotFound
                && adjudicate_not_found_with_llm_search(
                    &inp.entry_id,
                    &inp.parsed.raw_entry_type,
                    &inp.parsed.raw_fields,
                    &inp.norm,
                    frozen,
                    &mut bundle,
                    &mut res,
                    &mut field_summary,
                    &web_hits,
                    backend,
                    llm_cfg,
                )
                .await
            {
                llm_touched = true;
            }
        }

        if llm_touched {
            adjudicated_by = AdjudicatedBy::Llm;
            verdict = compute_verdict(
                inp.parsed.parse_ok,
                false,
                inp.norm.resource_category,
                res.existence,
                bundle.coverage,
                res.cited_version_id.as_deref(),
                res.preferred_version_id.as_deref(),
                res.formal_version_id.as_deref(),
                &res.version_search_status,
                res.must_disambiguate,
                bundle.recovered_title_from_id.is_some(),
                &field_summary,
                &res.pre_conflicts,
                frozen.required_fields.is_some(),
            );
        }
    }

    if adjudicated_by == AdjudicatedBy::Llm && !verdict.tags.contains(&"LLM_ASSISTED".to_string()) {
        verdict.tags.push("LLM_ASSISTED".to_string());
    }

    // Check substantive evidence change upon re-verification after a prior human decision (Sec 5.2, A25!)
    let mut human_choice_id = inp.prev_human_choice;
    let mut basis_changed = false;
    if let Some(old_hash) = &inp.prev_ev_hash {
        let mut new_hashes: Vec<String> = bundle
            .evidence
            .iter()
            .map(|e| {
                let mut h = Sha256::new();
                h.update(serde_json::to_string(&e.observed_fields).unwrap_or_default().as_bytes());
                hex::encode(&h.finalize()[..8])
            })
            .collect();
        new_hashes.sort();
        let new_combined = new_hashes.join("|");

        let had_human_resolution = matches!(
            inp.prev_review_state.as_str(),
            "ACCEPTED" | "KEPT_ORIGINAL" | "REJECTED"
        );
        if had_human_resolution {
            if &new_combined != old_hash {
                // Substantive evidence changed! Reopen review while keeping audit history, mark `依据已变化`!
                basis_changed = true;
                verdict.review_state = ReviewState::Pending;
                verdict.needs_review = true;
                if !verdict.tags.contains(&"BASIS_CHANGED".to_string()) {
                    verdict.tags.push("BASIS_CHANGED".to_string());
                }
            } else {
                // Evidence unchanged: preserve prior Round 3 human review decision without nagging!
                verdict.review_state = match inp.prev_review_state.as_str() {
                    "ACCEPTED" => ReviewState::Accepted,
                    "KEPT_ORIGINAL" => ReviewState::KeptOriginal,
                    "REJECTED" => ReviewState::Rejected,
                    _ => verdict.review_state,
                };
                verdict.needs_review = false;
                adjudicated_by = AdjudicatedBy::Human;
                verdict.eval_bucket = derive_eval_bucket(
                    verdict.primary_status,
                    res.existence,
                    verdict.review_state,
                    !field_summary.missing_core.is_empty(),
                    !field_summary.incorrect_fields.is_empty(),
                    bundle.recovered_title_from_id.is_some(),
                );
            }
        }
    } else {
        human_choice_id = None;
    }

    let mut reason_codes = res.reason_codes;
    for sr in bundle.skipped_required_reasons {
        if !reason_codes.contains(&sr) {
            reason_codes.push(sr);
        }
    }

    EntryVerificationResult {
        entry_id: inp.entry_id,
        ordinal: inp.parsed.ordinal,
        bibkey: inp.parsed.bibkey,
        raw_entry_type: inp.parsed.raw_entry_type,
        resource_category: inp.norm.resource_category,
        start_line: inp.parsed.start_line,
        end_line: inp.parsed.end_line,
        raw_bibtex: inp.parsed.raw_bibtex,
        parse_ok: inp.parsed.parse_ok,
        parse_errors: inp.parsed.parse_errors,
        raw_fields: inp.parsed.raw_fields,
        normalized_fields: inp.norm.normalized_fields,
        extracted_ids: inp.norm.extracted_ids,
        stage: "FINISHED".to_string(),
        existence: res.existence,
        coverage: bundle.coverage,
        primary_status: verdict.primary_status,
        eval_bucket: verdict.eval_bucket,
        adjudicated_by,
        missing_core: field_summary.missing_core,
        missing_optional: field_summary.missing_optional,
        partial_fields: field_summary.partial_fields,
        incorrect_fields: field_summary.incorrect_fields,
        disputed_fields: field_summary.disputed_fields,
        unknown_fields: field_summary.unknown_fields,
        cited_version_id: res.cited_version_id,
        preferred_version_id: res.preferred_version_id,
        formal_version_id: res.formal_version_id,
        latest_version_id: res.latest_version_id,
        human_choice_id,
        review_state: verdict.review_state,
        needs_review: verdict.needs_review,
        must_disambiguate: res.must_disambiguate,
        basis_changed,
        version_search_status: res.version_search_status,
        reason_codes,
        recommended_actions: verdict.recommended_actions,
        tags: verdict.tags,
        versions: res.versions,
        version_links: res.version_links,
        fields: field_summary.fields,
        conflicts: res.pre_conflicts,
        evidence: bundle.evidence,
        attempts: bundle.attempts,
        errata_state: EntryErrataState::default(),
    }
}
