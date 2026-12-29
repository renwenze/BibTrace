use crate::credentials::{protect_secret, unprotect_secret};
use crate::models::*;
use anyhow::{anyhow, Context, Result};
use chrono::{Duration, Utc};
use rusqlite::{backup::Backup, params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

const MIGRATION_001: &str = include_str!("../migrations/001_initial_schema.sql");
const MIGRATION_002: &str = include_str!("../migrations/002_v21_upgrades.sql");
const MIGRATION_003: &str = include_str!("../migrations/003_v22_errata.sql");

#[derive(Clone)]
pub struct Storage {
    db_path: PathBuf,
    writer: Arc<Mutex<Connection>>,
}

impl Storage {
    /// Opens or creates `bibtrace.sqlite3` in `BIBTRACE_DATA_DIR` (if set) or the user's local app data directory.
    pub fn open_default() -> Result<Self> {
        let base_dir = std::env::var("BIBTRACE_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("BibTrace")
            });
        std::fs::create_dir_all(&base_dir)?;
        Self::open(base_dir.join("bibtrace.sqlite3"))
    }

    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut conn = Connection::open(&db_path)?;
        Self::configure_pragmas(&conn)?;
        Self::apply_migrations(&db_path, &mut conn)?;
        Self::seed_default_providers(&conn)?;
        Ok(Self {
            db_path,
            writer: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn configure_pragmas(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )?;
        Ok(())
    }

    /// Creates a consistent SQLite backup prior to applying new migrations.
    /// Rolls back transaction on failure while keeping backup recovery file intact (A26).
    fn apply_migrations(db_path: &Path, conn: &mut Connection) -> Result<()> {
        let has_migrations_table: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);

        let current_version: i64 = if has_migrations_table {
            conn.query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
        } else {
            0
        };

        let migrations: &[(i64, &str, &str)] = &[
            (1, "001_initial_schema", MIGRATION_001),
            (2, "002_v21_upgrades", MIGRATION_002),
            (3, "003_v22_errata", MIGRATION_003),
        ];

        for &(ver, name, sql) in migrations {
            if ver <= current_version {
                continue;
            }
            if current_version > 0 && db_path != Path::new(":memory:") {
                let backup_path = db_path.with_extension(format!("pre_v{}.bak.sqlite3", ver));
                Self::create_consistent_backup(conn, &backup_path)?;
            }

            let mut hasher = Sha256::new();
            hasher.update(sql.as_bytes());
            let checksum = hex::encode(hasher.finalize());

            let tx = conn.transaction()?;
            tx.execute_batch(sql)
                .with_context(|| format!("Migration {} ({}) failed; transaction rolled back", ver, name))?;
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at, checksum) VALUES (?1, ?2, ?3, ?4)",
                params![ver, name, Utc::now().to_rfc3339(), checksum],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn create_consistent_backup(src: &Connection, dst_path: &Path) -> Result<()> {
        let mut dst = Connection::open(dst_path)?;
        let backup = Backup::new(src, &mut dst)?;
        backup.run_to_completion(100, StdDuration::from_millis(10), None)?;
        Ok(())
    }

    /// Simulates and tests migration rollback safety (used by A26 regression tests).
    pub fn try_apply_custom_migration(&self, ver: i64, name: &str, sql: &str) -> Result<Option<PathBuf>> {
        let mut conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let backup_path = if self.db_path != Path::new(":memory:") {
            let p = self.db_path.with_extension(format!("pre_v{}.bak.sqlite3", ver));
            Self::create_consistent_backup(&conn, &p)?;
            Some(p)
        } else {
            None
        };
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at, checksum) VALUES (?1, ?2, ?3, 'custom')",
            params![ver, name, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(backup_path)
    }

    fn seed_default_providers(conn: &Connection) -> Result<()> {
        let defaults: &[(&str, &str, &str, &str, &str, i32, i32, i32)] = &[
            (
                "crossref",
                r#"["lookup_id","search_title","fetch_record","find_versions"]"#,
                r#"["*"]"#,
                "1900-present",
                "REGISTRY",
                1,
                1,
                0,
            ),
            (
                "dblp",
                r#"["lookup_id","search_title","fetch_record","find_versions"]"#,
                r#"["cs","hci","cv","cl","ml","se","db"]"#,
                "1936-present",
                "INDEX",
                1,
                1,
                0,
            ),
            (
                "datacite",
                r#"["lookup_id","fetch_record"]"#,
                r#"["arxiv","dataset","software"]"#,
                "1990-present",
                "REGISTRY",
                1,
                1,
                0,
            ),
            (
                "arxiv",
                r#"["lookup_id","search_title","fetch_record","find_versions"]"#,
                r#"["arxiv"]"#,
                "1991-present",
                "DIRECT",
                1,
                1,
                0,
            ),
            (
                "acl_local",
                r#"["lookup_id","search_title","fetch_record","find_versions"]"#,
                r#"["acl","emnlp","naacl","eacl","coling","tacl","cl","findings","workshop"]"#,
                "1952-present",
                "DIRECT",
                1,
                1,
                0,
            ),
            (
                "openalex",
                r#"["lookup_id","search_title","fetch_record","find_versions"]"#,
                r#"["*"]"#,
                "1900-present",
                "INDEX",
                1,
                1,
                0,
            ),
            (
                "europe_pmc",
                r#"["lookup_id","search_title"]"#,
                r#"["biomed","neuro","psych","med","life"]"#,
                "1800-present",
                "INDEX",
                1,
                1,
                0,
            ),
            (
                "open_library",
                r#"["lookup_id","search_title"]"#,
                r#"["book","monograph","isbn"]"#,
                "1500-present",
                "REGISTRY",
                1,
                1,
                0,
            ),
            (
                "semantic_scholar",
                r#"["lookup_id","search_title","find_versions"]"#,
                r#"["*"]"#,
                "1900-present",
                "INDEX",
                1,
                1,
                0,
            ),
            (
                "ieee",
                r#"["lookup_id","search_title","fetch_record"]"#,
                r#"["ieee","cvpr","iccv","tpami","icse","infocom","sp"]"#,
                "1900-present",
                "DIRECT",
                0,
                0,
                1,
            ),
        ];

        for &(provider, ops, venues, years, mode, def_en, anon, req_key) in defaults {
            conn.execute(
                "INSERT OR IGNORE INTO provider_settings
                 (provider, supported_operations, venue_ids, year_range, access_mode, enabled_by_default, user_enabled, anonymous_supported, requires_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8)",
                params![provider, ops, venues, years, mode, def_en, anon, req_key],
            )?;
        }
        Ok(())
    }

    pub fn get_providers(&self, acl_snapshot_info: Option<(String, String)>) -> Result<Vec<ProviderStatusView>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT ps.provider, ps.supported_operations, ps.access_mode, ps.enabled_by_default,
                    ps.user_enabled, ps.anonymous_supported, ps.requires_key, ps.contact_email,
                    ps.last_sync_at, ps.last_test_at, ps.last_test_status, ps.last_test_message,
                    pc.key_fingerprint, pc.credential_state, pc.protection_scheme, pc.ciphertext
             FROM provider_settings ps
             LEFT JOIN protected_credentials pc ON ps.provider = pc.provider
             ORDER BY CASE ps.provider
                WHEN 'crossref' THEN 1
                WHEN 'openalex' THEN 2
                WHEN 'dblp' THEN 3
                WHEN 'acl_local' THEN 4
                WHEN 'arxiv' THEN 5
                WHEN 'datacite' THEN 6
                WHEN 'europe_pmc' THEN 7
                WHEN 'open_library' THEN 8
                WHEN 'semantic_scholar' THEN 9
                WHEN 'ieee' THEN 10
                ELSE 99 END",
        )?;

        let rows = stmt.query_map([], |row| {
            let provider: String = row.get(0)?;
            let ops_json: String = row.get(1)?;
            let access_mode_str: String = row.get(2)?;
            let enabled_by_default: i32 = row.get(3)?;
            let user_enabled: i32 = row.get(4)?;
            let anonymous_supported: i32 = row.get(5)?;
            let requires_key: i32 = row.get(6)?;
            let contact_email: Option<String> = row.get(7)?;
            let last_sync_at: Option<String> = row.get(8)?;
            let last_test_at: Option<String> = row.get(9)?;
            let _last_test_status: Option<String> = row.get(10)?;
            let last_test_message: Option<String> = row.get(11)?;
            let key_fingerprint: Option<String> = row.get(12)?;
            let cred_state_raw: Option<String> = row.get(13)?;
            let scheme: Option<String> = row.get(14)?;
            let ciphertext: Option<Vec<u8>> = row.get(15)?;

            Ok((
                provider,
                ops_json,
                access_mode_str,
                enabled_by_default != 0,
                user_enabled != 0,
                anonymous_supported != 0,
                requires_key != 0,
                contact_email,
                last_sync_at,
                last_test_at,
                last_test_message,
                key_fingerprint,
                cred_state_raw,
                scheme,
                ciphertext,
            ))
        })?;

        let mut out = Vec::new();
        for r in rows {
            let (
                provider,
                ops_json,
                access_mode_str,
                enabled_by_default,
                user_enabled,
                anonymous_supported,
                requires_key,
                contact_email,
                mut last_sync_at,
                last_test_at,
                last_test_message,
                key_fingerprint,
                cred_state_raw,
                scheme,
                ciphertext,
            ) = r?;

            let supported_operations: Vec<String> =
                serde_json::from_str(&ops_json).unwrap_or_default();
            let access_mode = match access_mode_str.as_str() {
                "DIRECT" => SourceRole::Direct,
                "REGISTRY" => SourceRole::Registry,
                "INDEX" => SourceRole::Index,
                _ => SourceRole::LinkOnly,
            };

            let mut credential_state = if let (Some(sc), Some(ct)) = (&scheme, &ciphertext) {
                if unprotect_secret(&provider, sc, ct).is_err() {
                    CredentialState::DecryptFailed
                } else {
                    match cred_state_raw.as_deref() {
                        Some("VALID") => CredentialState::Valid,
                        Some("AUTH_FAILED") => CredentialState::AuthFailed,
                        Some("PERMISSION_DENIED") => CredentialState::PermissionDenied,
                        Some("RATE_LIMITED") => CredentialState::RateLimited,
                        Some("TIMEOUT") => CredentialState::Timeout,
                        Some("SERVICE_ERROR") => CredentialState::ServiceError,
                        Some("STATUS_UNKNOWN") => CredentialState::StatusUnknown,
                        _ => CredentialState::PendingVerification,
                    }
                }
            } else if anonymous_supported {
                CredentialState::AnonymousAvailable
            } else {
                CredentialState::Unconfigured
            };

            let mut snapshot_version = None;
            let mut available = true;
            if provider == "acl_local" {
                if let Some((ver, synced)) = &acl_snapshot_info {
                    snapshot_version = Some(ver.clone());
                    if last_sync_at.is_none() {
                        last_sync_at = Some(synced.clone());
                    }
                } else {
                    available = false;
                }
            } else if requires_key {
                available = matches!(credential_state, CredentialState::Valid | CredentialState::PendingVerification);
                if !available && key_fingerprint.is_none() {
                    credential_state = CredentialState::Unconfigured;
                }
            }

            let meta = provider_ui_metadata(&provider);
            out.push(ProviderStatusView {
                provider,
                display_name_zh: meta.0.to_string(),
                display_name_en: meta.1.to_string(),
                purpose_zh: meta.2.to_string(),
                purpose_en: meta.3.to_string(),
                trigger_condition_zh: meta.4.to_string(),
                trigger_condition_en: meta.5.to_string(),
                apply_url: meta.6.map(|s| s.to_string()),
                supported_operations,
                access_mode,
                requires_network: meta.7,
                requires_key,
                anonymous_supported,
                enabled_by_default,
                user_enabled,
                credential_state,
                key_fingerprint,
                contact_email,
                snapshot_version,
                last_sync_at,
                last_test_at,
                last_test_message,
                available,
            });
        }
        Ok(out)
    }

    pub fn save_defaults(&self, enabled_providers: &[String], crossref_mailto: Option<&str>) -> Result<()> {
        let mut conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let enabled_set: BTreeSet<&str> = enabled_providers.iter().map(|s| s.as_str()).collect();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("SELECT provider FROM provider_settings")?;
            let all_providers: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .filter_map(|r| r.ok())
                .collect();
            for p in all_providers {
                let flag = if enabled_set.contains(p.as_str()) { 1 } else { 0 };
                tx.execute(
                    "UPDATE provider_settings SET user_enabled = ?1 WHERE provider = ?2",
                    params![flag, p],
                )?;
            }
            if let Some(email) = crossref_mailto {
                let clean = email.trim();
                let val = if clean.is_empty() { None } else { Some(clean) };
                tx.execute(
                    "UPDATE provider_settings SET contact_email = ?1 WHERE provider = 'crossref'",
                    params![val],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn reset_recommended_defaults(&self) -> Result<()> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        conn.execute(
            "UPDATE provider_settings SET user_enabled = enabled_by_default",
            [],
        )?;
        Ok(())
    }

    /// Encrypts and persists a provider API key without auto-enabling a source the user disabled (Sec 2.3/2.4).
    pub fn save_credential(&self, provider: &str, raw_key: &str, verified: bool) -> Result<String> {
        let sealed = protect_secret(provider, raw_key)?;
        let state = if verified {
            "VALID"
        } else {
            "PENDING_VERIFICATION"
        };
        let now = Utc::now().to_rfc3339();
        let verified_at = if verified { Some(now.clone()) } else { None };
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        conn.execute(
            "INSERT INTO protected_credentials (provider, ciphertext, protection_scheme, key_fingerprint, credential_state, updated_at, verified_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(provider) DO UPDATE SET
               ciphertext = excluded.ciphertext,
               protection_scheme = excluded.protection_scheme,
               key_fingerprint = excluded.key_fingerprint,
               credential_state = excluded.credential_state,
               updated_at = excluded.updated_at,
               verified_at = excluded.verified_at",
            params![
                provider,
                sealed.ciphertext,
                sealed.scheme,
                sealed.fingerprint,
                state,
                now,
                verified_at
            ],
        )?;
        Ok(sealed.fingerprint)
    }

    pub fn delete_credential(&self, provider: &str) -> Result<()> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        conn.execute(
            "DELETE FROM protected_credentials WHERE provider = ?1",
            params![provider],
        )?;
        Ok(())
    }

    /// Internal-only decryption for Rust HTTP adapters; never returned over Tauri IPC.
    pub(crate) fn get_decrypted_secret(&self, provider: &str) -> Result<Option<String>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let row: Option<(String, Vec<u8>)> = conn
            .query_row(
                "SELECT protection_scheme, ciphertext FROM protected_credentials WHERE provider = ?1",
                params![provider],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((scheme, blob)) => {
                let secret = unprotect_secret(provider, &scheme, &blob)?;
                Ok(Some(secret))
            }
            None => Ok(None),
        }
    }

    pub fn get_crossref_mailto(&self) -> Result<Option<String>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let email: Option<String> = conn
            .query_row(
                "SELECT contact_email FROM provider_settings WHERE provider = 'crossref'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(email.filter(|s| !s.trim().is_empty()))
    }

    pub fn record_provider_test(
        &self,
        provider: &str,
        state: CredentialState,
        message: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let state_str = serde_json::to_value(state)?
            .as_str()
            .unwrap_or("STATUS_UNKNOWN")
            .to_string();
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        conn.execute(
            "UPDATE provider_settings SET last_test_at = ?1, last_test_status = ?2, last_test_message = ?3 WHERE provider = ?4",
            params![now, state_str, message, provider],
        )?;
        conn.execute(
            "UPDATE protected_credentials
             SET credential_state = ?1,
                 verified_at = CASE WHEN ?1 = 'VALID' THEN ?2 ELSE verified_at END
             WHERE provider = ?3",
            params![state_str, now, provider],
        )?;
        Ok(())
    }

    pub fn get_cached_payload(&self, cache_key: &str, provider: &str) -> Result<Option<(String, String)>> {
        self.with_read_conn(|conn| {
            let now = Utc::now().to_rfc3339();
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT payload_json, fetched_at FROM cache
                     WHERE cache_key = ?1 AND provider = ?2 AND expires_at > ?3",
                    params![cache_key, provider, now],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn put_cached_payload(
        &self,
        cache_key: &str,
        provider: &str,
        adapter_version: &str,
        category: &str,
        payload_json: &str,
        ttl_hours: i64,
    ) -> Result<()> {
        let now = Utc::now();
        let expires = (now + Duration::hours(ttl_hours)).to_rfc3339();
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        conn.execute(
            "INSERT INTO cache (cache_key, provider, adapter_version, cache_category, payload_json, fetched_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(cache_key) DO UPDATE SET
               payload_json = excluded.payload_json,
               fetched_at = excluded.fetched_at,
               expires_at = excluded.expires_at",
            params![
                cache_key,
                provider,
                adapter_version,
                category,
                payload_json,
                now.to_rfc3339(),
                expires
            ],
        )?;
        Ok(())
    }

    pub fn clear_cache(&self, provider: Option<&str>) -> Result<usize> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let deleted = match provider {
            Some(p) => conn.execute("DELETE FROM cache WHERE provider = ?1", params![p])?,
            None => conn.execute("DELETE FROM cache", [])?,
        };
        Ok(deleted)
    }

    pub fn get_default_required_fields(&self) -> Result<Vec<String>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE setting_key = 'default_required_fields'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(serde_json::from_str(&s).unwrap_or_else(|_| {
                DEFAULT_REQUIRED_FIELDS.iter().map(|f| (*f).to_string()).collect()
            })),
            None => Ok(DEFAULT_REQUIRED_FIELDS.iter().map(|f| (*f).to_string()).collect()),
        }
    }

    pub fn save_default_required_fields(&self, fields: &[String]) -> Result<()> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let cleaned: Vec<String> = fields
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| ALL_CONFIGURABLE_REQUIRED_FIELDS.contains(&s.as_str()))
            .collect();
        conn.execute(
            "INSERT INTO app_settings (setting_key, value_json, updated_at)
             VALUES ('default_required_fields', ?1, ?2)
             ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![serde_json::to_string(&cleaned)?, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn get_llm_settings(&self) -> Result<LlmSettingsView> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let cfg_raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE setting_key = 'llm_assist_config'",
                [],
                |r| r.get(0),
            )
            .optional()?;

        let cfg_val: serde_json::Value = cfg_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));

        let has_stored_cred = conn
            .query_row(
                "SELECT COUNT(*) FROM protected_credentials WHERE provider = 'llm_assist'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        let base_url = cfg_val
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or("https://api.openai.com/v1")
            .to_string();
        let is_local_endpoint = base_url.starts_with("http://localhost:")
            || base_url.starts_with("http://127.0.0.1:")
            || base_url.starts_with("https://localhost:");
        // Default `enabled_by_default` to `true` whenever an LLM credential or local endpoint is configured,
        // unless the user explicitly saved `enabled_by_default: false`.
        let enabled_by_default = cfg_val
            .get("enabled_by_default")
            .and_then(|v| v.as_bool())
            .unwrap_or(has_stored_cred || is_local_endpoint);
        let model = cfg_val
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("gpt-4o-mini")
            .to_string();
        let last_test_at = cfg_val
            .get("last_test_at")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let last_test_message = cfg_val
            .get("last_test_message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let cred_row: Option<(String, String, Vec<u8>, String)> = conn
            .query_row(
                "SELECT key_fingerprint, credential_state, ciphertext, protection_scheme
                 FROM protected_credentials WHERE provider = 'llm_assist'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;

        let is_local_ollama = base_url.starts_with("http://localhost:")
            || base_url.starts_with("http://127.0.0.1:")
            || base_url.starts_with("https://localhost:");

        let (has_api_key, key_fingerprint, credential_state) = match cred_row {
            Some((fp, st, ct, sc)) => {
                if unprotect_secret("llm_assist", &sc, &ct).is_err() {
                    (false, Some(fp), CredentialState::DecryptFailed)
                } else {
                    let cs = match st.as_str() {
                        "VALID" => CredentialState::Valid,
                        "AUTH_FAILED" => CredentialState::AuthFailed,
                        "PERMISSION_DENIED" => CredentialState::PermissionDenied,
                        "SERVICE_ERROR" => CredentialState::ServiceError,
                        _ => CredentialState::PendingVerification,
                    };
                    (true, Some(fp), cs)
                }
            }
            None => {
                if is_local_ollama {
                    (false, None, CredentialState::AnonymousAvailable)
                } else {
                    (false, None, CredentialState::Unconfigured)
                }
            }
        };

        let available = !base_url.trim().is_empty()
            && !model.trim().is_empty()
            && (has_api_key || is_local_ollama)
            && !matches!(
                credential_state,
                CredentialState::AuthFailed | CredentialState::DecryptFailed
            );

        Ok(LlmSettingsView {
            enabled_by_default,
            base_url,
            model,
            has_api_key,
            key_fingerprint,
            credential_state,
            last_test_at,
            last_test_message,
            available,
        })
    }

    pub fn save_llm_settings(&self, req: &SaveLlmSettingsRequest) -> Result<LlmSettingsView> {
        {
            let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
            let existing_raw: Option<String> = conn
                .query_row(
                    "SELECT value_json FROM app_settings WHERE setting_key = 'llm_assist_config'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let mut obj = existing_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .unwrap_or_else(|| serde_json::json!({}));

            obj["enabled_by_default"] = serde_json::json!(req.enabled_by_default);
            obj["base_url"] = serde_json::json!(req.base_url.trim().trim_end_matches('/'));
            obj["model"] = serde_json::json!(req.model.trim());

            conn.execute(
                "INSERT INTO app_settings (setting_key, value_json, updated_at)
                 VALUES ('llm_assist_config', ?1, ?2)
                 ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                params![serde_json::to_string(&obj)?, Utc::now().to_rfc3339()],
            )?;
        }

        if req.clear_api_key {
            self.delete_credential("llm_assist")?;
        } else if let Some(k) = &req.api_key {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                self.save_credential("llm_assist", trimmed, false)?;
            }
        }
        self.get_llm_settings()
    }

    pub fn record_llm_test(&self, state: CredentialState, message: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let state_str = serde_json::to_value(state)?
            .as_str()
            .unwrap_or("STATUS_UNKNOWN")
            .to_string();
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let existing_raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE setting_key = 'llm_assist_config'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut obj = existing_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        obj["last_test_at"] = serde_json::json!(now);
        obj["last_test_message"] = serde_json::json!(message);
        conn.execute(
            "INSERT INTO app_settings (setting_key, value_json, updated_at)
             VALUES ('llm_assist_config', ?1, ?2)
             ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![serde_json::to_string(&obj)?, now],
        )?;
        conn.execute(
            "UPDATE protected_credentials
             SET credential_state = ?1,
                 verified_at = CASE WHEN ?1 = 'VALID' THEN ?2 ELSE verified_at END
             WHERE provider = 'llm_assist'",
            params![state_str, now],
        )?;
        Ok(())
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T>,
    {
        let mut guard = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        f(&mut guard)
    }

    /// Opens a concurrent WAL reader connection for file-backed SQLite databases so UI read queries
    /// NEVER contend with background verification writes! Falls back to `with_conn` only for `:memory:`.
    pub fn with_read_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        if self.db_path == Path::new(":memory:") {
            let guard = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
            return f(&guard);
        }
        let rconn = Connection::open_with_flags(
            &self.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = rconn.busy_timeout(StdDuration::from_millis(3000));
        f(&rconn)
    }

    pub fn next_event_seq(tx: &rusqlite::Transaction<'_>, run_id: &str) -> Result<i64> {
        let max_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE run_id = ?1",
            params![run_id],
            |r| r.get(0),
        )?;
        Ok(max_seq + 1)
    }

    pub fn append_event_tx(tx: &rusqlite::Transaction<'_>, ev: &RunEvent) -> Result<()> {
        tx.execute(
            "INSERT INTO events (run_id, seq, revision, at, event_type, entry_id, payload_json, counts_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                ev.run_id,
                ev.seq,
                ev.revision,
                ev.at,
                ev.event_type,
                ev.entry_id,
                serde_json::to_string(&ev.payload)?,
                serde_json::to_string(&ev.counts)?,
            ],
        )?;
        Ok(())
    }

    pub fn list_events_after(&self, run_id: &str, after_seq: i64) -> Result<Vec<RunEvent>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq, run_id, revision, at, event_type, entry_id, payload_json, counts_json
                 FROM events WHERE run_id = ?1 AND seq > ?2 ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map(params![run_id, after_seq], |r| {
                let payload_str: String = r.get(6)?;
                let counts_str: String = r.get(7)?;
                Ok(RunEvent {
                    seq: r.get(0)?,
                    run_id: r.get(1)?,
                    revision: r.get(2)?,
                    at: r.get(3)?,
                    event_type: r.get(4)?,
                    entry_id: r.get(5)?,
                    payload: serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null),
                    counts: serde_json::from_str(&counts_str).unwrap_or_default(),
                })
            })?;
            let mut events = Vec::new();
            for ev in rows {
                events.push(ev?);
            }
            Ok(events)
        })
    }

    pub fn save_report_revision_tx(
        tx: &rusqlite::Transaction<'_>,
        run_id: &str,
        revision: i64,
        reason: &str,
        snapshot: &RunReportSnapshot,
    ) -> Result<()> {
        tx.execute(
            "INSERT OR REPLACE INTO report_revisions (run_id, revision, trigger_reason, snapshot_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                run_id,
                revision,
                reason,
                serde_json::to_string(snapshot)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn get_report_revision(
        &self,
        run_id: &str,
        revision: Option<i64>,
    ) -> Result<Option<RunReportSnapshot>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let json_opt: Option<String> = match revision {
            Some(rev) => conn
                .query_row(
                    "SELECT snapshot_json FROM report_revisions WHERE run_id = ?1 AND revision = ?2",
                    params![run_id, rev],
                    |r| r.get(0),
                )
                .optional()?,
            None => conn
                .query_row(
                    "SELECT snapshot_json FROM report_revisions WHERE run_id = ?1 ORDER BY revision DESC LIMIT 1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()?,
        };
        match json_opt {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn list_revisions(&self, run_id: &str) -> Result<Vec<(i64, String, String)>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT revision, trigger_reason, created_at FROM report_revisions WHERE run_id = ?1 ORDER BY revision DESC",
        )?;
        let rows = stmt.query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_run(&self, run_id: &str) -> Result<()> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        conn.execute("DELETE FROM runs WHERE run_id = ?1", params![run_id])?;
        Ok(())
    }

    pub fn list_runs(&self, include_samples: bool) -> Result<Vec<RunOverview>> {
        let conn = self.writer.lock().map_err(|_| anyhow!("DB mutex poisoned"))?;
        let sql = if include_samples {
            "SELECT run_id FROM runs ORDER BY created_at DESC"
        } else {
            "SELECT run_id FROM runs WHERE is_sample = 0 ORDER BY created_at DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        drop(conn);

        let mut list = Vec::new();
        for id in ids {
            if let Some(ov) = self.get_run_overview(&id)? {
                list.push(ov);
            }
        }
        Ok(list)
    }

    pub fn get_run_overview(&self, run_id: &str) -> Result<Option<RunOverview>> {
        self.with_read_conn(|conn| {
        let row = conn
            .query_row(
                "SELECT run_id, parent_run_id, is_sample, file_name, file_path, file_sha256, file_encoding,
                        status, current_stage, current_revision, rules_version, app_version, language,
                        scanned_blocks, directive_count, total_entries, paper_count, other_resource_count,
                        parse_error_count, duplicate_key_count, queued_count, active_count, retry_wait_count,
                        processed_count, cancelled_count, directives_json, warnings_json,
                        created_at, started_at, finished_at, updated_at, fallback_policy, use_historical_cache,
                        required_fields_json, llm_assist_enabled
                 FROM runs WHERE run_id = ?1",
                params![run_id],
                |r| {
                    let directives_str: String = r.get(25)?;
                    let warnings_str: String = r.get(26)?;
                    let fallback_policy: String = r.get(31)?;
                    let use_cache: i32 = r.get(32)?;
                    let req_fields_json: Option<String> = r.get(33)?;
                    let llm_enabled: i32 = r.get(34)?;
                    Ok((
                        RunOverview {
                            run_id: r.get(0)?,
                            parent_run_id: r.get(1)?,
                            is_sample: r.get::<_, i32>(2)? != 0,
                            file_name: r.get(3)?,
                            file_path: r.get(4)?,
                            file_sha256: r.get(5)?,
                            file_encoding: r.get(6)?,
                            status: r.get(7)?,
                            current_stage: r.get(8)?,
                            revision: r.get(9)?,
                            rules_version: r.get(10)?,
                            app_version: r.get(11)?,
                            language: r.get(12)?,
                            counts: RunProgressCounts {
                                total: r.get::<_, i64>(15)? as usize,
                                queued: r.get::<_, i64>(20)? as usize,
                                active: r.get::<_, i64>(21)? as usize,
                                retry_wait: r.get::<_, i64>(22)? as usize,
                                processed: r.get::<_, i64>(23)? as usize,
                                cancelled: r.get::<_, i64>(24)? as usize,
                                scanned_blocks: r.get::<_, i64>(13)? as usize,
                                directive_count: r.get::<_, i64>(14)? as usize,
                                paper_count: r.get::<_, i64>(16)? as usize,
                                other_resource_count: r.get::<_, i64>(17)? as usize,
                                parse_error_count: r.get::<_, i64>(18)? as usize,
                                duplicate_key_count: r.get::<_, i64>(19)? as usize,
                                ..Default::default()
                            },
                            frozen_sources: None,
                            directives: serde_json::from_str(&directives_str).unwrap_or_default(),
                            warnings: serde_json::from_str(&warnings_str).unwrap_or_default(),
                            created_at: r.get(27)?,
                            started_at: r.get(28)?,
                            finished_at: r.get(29)?,
                            updated_at: r.get(30)?,
                        },
                        fallback_policy,
                        use_cache != 0,
                        req_fields_json,
                        llm_enabled != 0,
                    ))
                },
            )
            .optional()?;

        let Some((mut ov, fallback_policy, use_historical_cache, req_fields_json, llm_enabled)) = row else {
            return Ok(None);
        };

        let required_fields = req_fields_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok());

        // Populate live status & tag counts + frozen_sources
        Self::populate_overview_aggregates(
            conn,
            &mut ov,
            &fallback_policy,
            use_historical_cache,
            required_fields,
            llm_enabled,
        )?;
        Ok(Some(ov))
        })
    }

    pub(crate) fn populate_overview_aggregates(
        conn: &Connection,
        ov: &mut RunOverview,
        fallback_policy: &str,
        use_historical_cache: bool,
        required_fields: Option<Vec<String>>,
        enable_llm_assist: bool,
    ) -> Result<()> {
        // Count ONLY processed (`FINISHED` / `CANCELLED`) entries so queued/active unstarted rows
        // are NEVER falsely counted under `SYSTEM_ERROR` ("解析或网络异常")!
        let mut status_stmt = conn.prepare(
            "SELECT primary_status, COUNT(*) FROM entries
             WHERE run_id = ?1 AND stage IN ('FINISHED', 'CANCELLED')
             GROUP BY primary_status",
        )?;
        let status_rows = status_stmt.query_map(params![ov.run_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })?;
        for sr in status_rows {
            let (k, v) = sr?;
            ov.counts.primary_status_counts.insert(k, v);
        }

        let mut bucket_stmt = conn.prepare(
            "SELECT eval_bucket, COUNT(*) FROM entries
             WHERE run_id = ?1 AND stage IN ('FINISHED', 'CANCELLED')
             GROUP BY eval_bucket",
        )?;
        let bucket_rows = bucket_stmt.query_map(params![ov.run_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })?;
        for br in bucket_rows {
            let (k, v) = br?;
            ov.counts.eval_bucket_counts.insert(k, v);
        }

        let mut adj_stmt = conn.prepare(
            "SELECT adjudicated_by, COUNT(*) FROM entries
             WHERE run_id = ?1 AND stage = 'FINISHED'
             GROUP BY adjudicated_by",
        )?;
        let adj_rows = adj_stmt.query_map(params![ov.run_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })?;
        for ar in adj_rows {
            let (k, v) = ar?;
            ov.counts.adjudicated_by_counts.insert(k, v);
        }

        let mut tag_stmt =
            conn.prepare("SELECT tags_json, review_state FROM entries WHERE run_id = ?1")?;
        let tag_rows = tag_stmt.query_map(params![ov.run_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut pending_review = 0usize;
        let mut tag_map: BTreeMap<String, usize> = BTreeMap::new();
        for tr in tag_rows {
            let (tjson, rstate) = tr?;
            if rstate == "PENDING" || rstate == "DEFERRED" {
                pending_review += 1;
            }
            if let Ok(tags) = serde_json::from_str::<Vec<String>>(&tjson) {
                for t in tags {
                    *tag_map.entry(t).or_insert(0) += 1;
                }
            }
        }
        ov.counts.pending_review_entries = pending_review;
        ov.counts.tag_counts = tag_map;

        // Same-version duplicate metrics: group size n contributes (1, n, n - 1)
        let mut dup_stmt = conn.prepare(
            "SELECT dg.group_id, COUNT(dm.entry_id)
             FROM duplicate_groups dg
             JOIN duplicate_members dm ON dg.group_id = dm.group_id
             WHERE dg.run_id = ?1 AND dg.group_kind = 'DUPLICATE_VERSION' AND dg.review_state != 'REJECTED'
             GROUP BY dg.group_id",
        )?;
        let dup_rows = dup_stmt.query_map(params![ov.run_id], |r| Ok(r.get::<_, i64>(1)? as usize))?;
        let mut g_cnt = 0usize;
        let mut e_cnt = 0usize;
        let mut red_cnt = 0usize;
        for dr in dup_rows {
            let n = dr?;
            if n >= 2 {
                g_cnt += 1;
                e_cnt += n;
                red_cnt += n - 1;
            }
        }
        ov.counts.same_version_dup_groups = g_cnt;
        ov.counts.same_version_dup_entries = e_cnt;
        ov.counts.reducible_entries = red_cnt;

        // Frozen run_sources
        let mut src_stmt = conn.prepare(
            "SELECT provider, requested, effective, skipped, skip_reason, index_version
             FROM run_sources WHERE run_id = ?1 ORDER BY provider",
        )?;
        let src_rows: Vec<(String, bool, bool, bool, Option<String>, Option<String>)> = src_stmt
            .query_map(params![ov.run_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i32>(1)? != 0,
                    r.get::<_, i32>(2)? != 0,
                    r.get::<_, i32>(3)? != 0,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();

        if !src_rows.is_empty() {
            let mut requested_sources = Vec::new();
            let mut effective_sources = Vec::new();
            let mut skipped_sources = Vec::new();
            let mut skip_reasons = BTreeMap::new();
            let mut index_versions = BTreeMap::new();
            for (p, req, eff, skp, reason, idx_ver) in src_rows {
                if req {
                    requested_sources.push(p.clone());
                }
                if eff {
                    effective_sources.push(p.clone());
                }
                if skp {
                    skipped_sources.push(p.clone());
                    if let Some(rsn) = reason {
                        skip_reasons.insert(p.clone(), rsn);
                    }
                }
                if let Some(iv) = idx_ver {
                    index_versions.insert(p, iv);
                }
            }
            ov.frozen_sources = Some(FrozenSourceConfig {
                requested_sources,
                effective_sources,
                skipped_sources,
                skip_reasons,
                fallback_policy: fallback_policy.to_string(),
                use_historical_cache,
                rules_version: ov.rules_version.clone(),
                index_versions,
                required_fields,
                enable_llm_assist,
            });
        }
        Ok(())
    }
}

fn provider_ui_metadata(
    provider: &str,
) -> (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    bool,
) {
    match provider {
        "crossref" => (
            "Crossref",
            "Crossref",
            "官方 DOI 登记注册元数据、作者、卷期页码与预印本-正式版关联",
            "Official DOI registry metadata, authors, pagination, and preprint-formal relations",
            "默认勾选：通用 DOI 直查与补充题名检索（可选填联系邮箱进入礼貌池）",
            "Default enabled: DOI lookup & bibliographic search (optional polite-pool email)",
            Some("https://www.crossref.org/documentation/retrieve-metadata/rest-api/"),
            true,
        ),
        "dblp" => (
            "DBLP",
            "DBLP Computer Science Bibliography",
            "计算机会议与期刊权威书目索引，区分 CoRR 预印本与正式会议/期刊条目",
            "Computer science conference & journal index distinguishing CoRR vs formal venues",
            "默认勾选：计算机科学独立题名检索与作者/会议记录核验",
            "Default enabled: Independent title lookup & CS venue verification",
            Some("https://dblp.org/faq/How+to+use+the+dblp+search+API.html"),
            true,
        ),
        "datacite" => (
            "DataCite",
            "DataCite",
            "核验 arXiv 原生 DOI (10.48550)、科学数据集与软件登记记录",
            "Verifies arXiv native DOIs (10.48550), datasets, and software DOI registrations",
            "默认按需调用：Crossref 未命中、10.48550 前缀或数据集/软件条目",
            "On-demand: Crossref miss, 10.48550 arXiv DOIs, or dataset/software entries",
            Some("https://support.datacite.org/docs/how-do-i-query-the-rest-api-and-whats-in-the-response"),
            true,
        ),
        "arxiv" => (
            "arXiv",
            "arXiv e-Print Archive",
            "核验预印本基础 ID、指定 vN 版本快照、提交/修订日期及回填发表信息",
            "Verifies arXiv base ID, specific vN revision dates, and optional journal-ref/DOI",
            "默认按需调用：含 arXiv ID、疑似预印本或正式版反向核对（严格 >=3s 限速批查）",
            "On-demand: Preprint IDs, preprint candidates, or reverse checks (>=3s rate limit)",
            Some("https://info.arxiv.org/help/api/tou.html"),
            true,
        ),
        "acl_local" => (
            "ACL Anthology 本地索引",
            "ACL Anthology Local Index",
            "本地毫秒级核验 CL/NLP 官方卷目，精准区分 Main、Findings、Workshop 与 Demo",
            "Millisecond local CL/NLP official archive distinguishing Main, Findings, Workshop & Demo",
            "默认勾选：离线/在线均可直查题名、Anthology ID 并追查预印本正式发表版",
            "Default enabled: Local title/ID lookup & formal NLP venue verification",
            Some("https://aclanthology.org/faq/api/"),
            false,
        ),
        "openalex" => (
            "OpenAlex",
            "OpenAlex",
            "全学科 2.5 亿+ 文献广谱召回与多出版位置补充（自然科学、医学、社科、工程）",
            "All-discipline 250M+ works recall & publication locations (STEM, biomed, social sciences)",
            "默认勾选：跨学科题名检索与 DOI/出版链接发现，支持 API Key 或免密调用",
            "Default enabled: All-discipline title recall & location discovery (keyless or API key)",
            Some("https://help.openalex.org/api/authentication/"),
            true,
        ),
        "europe_pmc" => (
            "Europe PMC / PubMed",
            "Europe PMC / PubMed",
            "生物医学、神经科学、心理学与生命科学权威文献库（覆盖 MEDLINE / PubMed / PMC）",
            "Biomedical, neuroscience, psychology & life sciences archive (PubMed / MEDLINE / PMC)",
            "默认勾选：生命科学/神经科学/医学期刊精准核验（公开免密接口）",
            "Default enabled: Life sciences, neuroscience & medical journal verification (no key req)",
            Some("https://europepmc.org/RestfulWebService"),
            true,
        ),
        "open_library" => (
            "Open Library (图书与 ISBN)",
            "Open Library (Books & ISBN)",
            "全球纸质专著、经典教材与多版次图书权威书目库（原生支持无 DOI 图书与 ISBN 核验）",
            "Global printed books, monographs & multi-edition ISBN registry (covers non-DOI books)",
            "默认勾选：@book / @inbook 专著题名+作者及 ISBN 检索与历史版次核对（公开免密接口）",
            "Default enabled: @book / @inbook title+author & ISBN multi-edition lookup (no key req)",
            Some("https://openlibrary.org/developers/api"),
            true,
        ),
        "semantic_scholar" => (
            "Semantic Scholar",
            "Semantic Scholar Academic Graph",
            "外部标识符桥接与疑难候选消歧补充查询",
            "External identifier bridging and fallback recall for ambiguous candidates",
            "默认仅补查：初步匹配无果、候选冲突或版本关系不明时触发",
            "Fallback only: Triggered when initial match fails, conflicts, or version link is unclear",
            Some("https://www.semanticscholar.org/product/api"),
            true,
        ),
        "ieee" => (
            "IEEE Xplore Metadata API",
            "IEEE Xplore Metadata API",
            "IEEE 会议与期刊（如 CVPR、ICCV、TPAMI 等）出版方官方直连元数据核验",
            "Direct publisher metadata verification for IEEE conferences & journals (CVPR, ICCV, etc.)",
            "默认关闭：配置有效 API Key 并通过连接测试后，按 IEEE 文献路由调用",
            "Default off: Enabled after configuring & testing valid API key for IEEE venues",
            Some("https://developer.ieee.org/docs/read/Searching_the_IEEE_Xplore_Metadata_API"),
            true,
        ),
        _ => (
            "其他外部来源",
            "External Provider",
            "附加文献参考链接",
            "Supplementary bibliographic link",
            "按适配器能力展示",
            "Shown per adapter capability",
            None,
            true,
        ),
    }
}
