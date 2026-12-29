use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const RULES_VERSION: &str = "2.2.0";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Which round of the 3-stage adjudication pipeline finalized this entry's current verdict:
/// Round 1 (`RULE`) -> Round 2 (`LLM`, live search & conservative arbiter) -> Round 3 (`HUMAN` errata workbench).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AdjudicatedBy {
    #[default]
    Rule,
    Llm,
    Human,
}

/// Clean 7-way mutually-exclusive classification for Stage-3 Interactive Errata Workbench:
/// 1. `PASS` (通过)
/// 2. `FIELD_ISSUE` (关键字段错误 / 缺失)
/// 3. `FORMAL_UPGRADE` (可升级正式版 — separated from duplicates!)
/// 4. `DUPLICATE` (重复引用 — grouped side-by-side!)
/// 5. `AMBIGUOUS` (待人工消歧)
/// 6. `NOT_FOUND` (暂未检出出处)
/// 7. `SYSTEM_ERROR` (解析或网络异常)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvaluationBucket {
    SystemError,
    NotFound,
    Ambiguous,
    Duplicate,
    #[serde(alias = "VERSION_OR_DUPLICATE")]
    FormalUpgrade,
    FieldIssue,
    #[default]
    Pass,
}

/// Stage-3 Human Errata decision & override state stored per entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EntryErrataState {
    #[serde(default)]
    pub handled: bool,
    /// `"NONE"` | `"APPLY_FIELDS"` | `"KEEP_ORIGINAL"` | `"UPGRADE_FORMAL"` | `"SELECT_CANDIDATE"`
    /// | `"DELETE_ENTRY"` | `"MERGE_DUPLICATE_DELETE"` | `"MANUAL_BIBTEX"`
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub accepted_fields: Vec<String>,
    pub target_version_id: Option<String>,
    pub merged_into_bibkey: Option<String>,
    pub custom_bibtex: Option<String>,
    pub note: Option<String>,
    pub updated_at: Option<String>,
}

/// All user-selectable completeness fields on the Start Page.
pub const DEFAULT_REQUIRED_FIELDS: &[&str] = &["title", "author", "year", "venue"];
pub const ALL_CONFIGURABLE_REQUIRED_FIELDS: &[&str] = &[
    "title",
    "author",
    "year",
    "venue",
    "doi",
    "pages",
    "volume",
    "number",
    "publisher",
    "url",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceRole {
    Direct,
    Registry,
    Index,
    LinkOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProviderAttemptStatus {
    Ok,
    NoMatch,
    RateLimited,
    Timeout,
    AccessDenied,
    Disabled,
    SkippedByUser,
    Unsupported,
    InvalidResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CredentialState {
    Unconfigured,
    AnonymousAvailable,
    PendingVerification,
    Valid,
    AuthFailed,
    PermissionDenied,
    RateLimited,
    Timeout,
    ServiceError,
    StatusUnknown,
    DecryptFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LinkState {
    Read,
    IdDerived,
    AccessLimited,
    Broken,
    Unchecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExistenceStatus {
    Confirmed,
    IndexOnly,
    Ambiguous,
    NotFound,
    InsufficientInput,
    CheckFailed,
    NotChecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CoverageStatus {
    Complete,
    Partial,
    Failed,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FieldStatus {
    Match,
    Equivalent,
    MissingCore,
    MissingOptional,
    Incorrect,
    Partial,
    Disputed,
    Unknown,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FieldSeverity {
    None,
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConflictState {
    AutoResolved,
    Open,
    HumanResolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewState {
    NotRequired,
    Pending,
    Accepted,
    KeptOriginal,
    Deferred,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrimaryStatus {
    ParseError,
    Cancelled,
    Unsupported,
    CheckFailed,
    Review,
    Error,
    Unverified,
    Incomplete,
    UpdateAvailable,
    Pass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResourceCategory {
    ConferencePaper,
    JournalPaper,
    Preprint,
    Book,
    BookChapter,
    Dataset,
    Software,
    Webpage,
    Unknown,
}

impl ResourceCategory {
    pub fn is_paper(&self) -> bool {
        matches!(
            self,
            ResourceCategory::ConferencePaper
                | ResourceCategory::JournalPaper
                | ResourceCategory::Preprint
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DuplicateGroupKind {
    DuplicateBibkey,
    LocalSuspected,
    DuplicateVersion,
    MultipleVersions,
    NearDuplicate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStatusView {
    pub provider: String,
    pub display_name_zh: String,
    pub display_name_en: String,
    pub purpose_zh: String,
    pub purpose_en: String,
    pub trigger_condition_zh: String,
    pub trigger_condition_en: String,
    pub apply_url: Option<String>,
    pub supported_operations: Vec<String>,
    pub access_mode: SourceRole,
    pub requires_network: bool,
    pub requires_key: bool,
    pub anonymous_supported: bool,
    pub enabled_by_default: bool,
    pub user_enabled: bool,
    pub credential_state: CredentialState,
    pub key_fingerprint: Option<String>,
    pub contact_email: Option<String>,
    pub snapshot_version: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_test_at: Option<String>,
    pub last_test_message: Option<String>,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorName {
    pub raw: String,
    pub family: String,
    pub given: String,
    pub normalized_full: String,
    pub initials: String,
    pub is_institution: bool,
    pub is_others: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtractedIds {
    pub doi: Option<String>,
    pub extra_dois: Vec<String>,
    pub arxiv_id: Option<String>,
    pub arxiv_version: Option<String>,
    pub acl_id: Option<String>,
    pub dblp_key: Option<String>,
    pub openreview_id: Option<String>,
    pub isbn: Option<String>,
    pub urls: Vec<String>,
    pub conflicting_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectiveBlock {
    pub kind: String, // "@string" | "@comment" | "@preamble" | "unparsed_segment"
    pub start_line: usize,
    pub end_line: usize,
    pub key: Option<String>,
    pub raw_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub evidence_id: String,
    pub provider: String,
    pub source_role: SourceRole,
    pub record_id: String,
    pub record_url: Option<String>,
    pub url_label: String,
    pub retrieved_at: String,
    pub link_state: LinkState,
    pub observed_fields: BTreeMap<String, String>,
    pub origin_upstream: Option<String>,
    pub snapshot_hash: String,
    pub from_cache: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateVersion {
    pub version_id: String,
    pub work_id: Option<String>,
    pub version_type: String,
    pub label: String,
    pub title: String,
    pub normalized_title: String,
    pub authors: Vec<AuthorName>,
    pub year: Option<i32>,
    #[serde(default)]
    pub alt_years: Vec<i32>,
    pub date_type: Option<String>,
    pub date_raw: Option<String>,
    pub date_precision: String,
    pub venue: Option<String>,
    pub track: Option<String>,
    pub volume: Option<String>,
    pub number: Option<String>,
    pub pages: Option<String>,
    pub article_number: Option<String>,
    pub publisher: Option<String>,
    #[serde(default)]
    pub alt_publishers: Vec<String>,
    #[serde(default)]
    pub isbn: Option<String>,
    #[serde(default)]
    pub editors: Vec<AuthorName>,
    pub doi: Option<String>,
    pub arxiv_id: Option<String>,
    pub arxiv_version: Option<String>,
    pub acl_id: Option<String>,
    pub dblp_key: Option<String>,
    pub openreview_id: Option<String>,
    pub journal_ref: Option<String>,
    pub canonical_url: Option<String>,
    pub score: f64,
    pub match_track: String,
    pub source_role: SourceRole,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionLinkRecord {
    pub link_id: String,
    pub from_version_id: String,
    pub to_version_id: String,
    pub relation_type: String,
    pub auto_linked: bool,
    pub reason: String,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorDiffItem {
    pub position: usize,
    pub input_author: Option<String>,
    pub reference_author: Option<String>,
    pub diff_kind: String, // "MATCH" | "EQUIVALENT" | "INITIAL_COMPATIBLE" | "MISSING_AUTHOR" | "EXTRA_AUTHOR" | "ORDER_SWAP" | "TRUNCATED_ET_AL" | "MISMATCH"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldComparison {
    pub field: String,
    pub raw: Option<String>,
    pub normalized: Option<String>,
    pub reference_value: Option<String>,
    pub preferred_value: Option<String>,
    pub status: FieldStatus,
    pub severity: FieldSeverity,
    pub author_diffs: Vec<AuthorDiffItem>,
    pub evidence_ids: Vec<String>,
    pub reason: String,
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictAlternative {
    pub value: String,
    pub version_id: Option<String>,
    pub evidence_id: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictRecord {
    pub conflict_id: String,
    #[serde(rename = "type")]
    pub conflict_type: String,
    pub field: String,
    pub alternatives: Vec<ConflictAlternative>,
    pub state: ConflictState,
    pub selected_value: Option<String>,
    pub rule_id: String,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HumanDecisionRecord {
    pub decision_id: String,
    pub revision: i64,
    pub target_type: String,
    pub target_id: String,
    pub entry_id: Option<String>,
    pub conflict_id: Option<String>,
    pub action: String,
    pub actor: String,
    pub previous_state: serde_json::Value,
    pub new_state: serde_json::Value,
    pub selected_value: Option<String>,
    pub rationale: Option<String>,
    pub undone: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAttemptLog {
    pub attempt_id: String,
    pub entry_id: Option<String>,
    pub stage: String,
    pub round: u32,
    pub provider: String,
    pub operation: String,
    pub sanitized_query: String,
    pub status: ProviderAttemptStatus,
    pub http_status: Option<u16>,
    pub candidates_count: usize,
    pub from_cache: bool,
    pub elapsed_ms: u64,
    pub error_detail: Option<String>,
    pub attempted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryVerificationResult {
    pub entry_id: String,
    pub ordinal: usize,
    pub bibkey: String,
    pub raw_entry_type: String,
    pub resource_category: ResourceCategory,
    pub start_line: usize,
    pub end_line: usize,
    pub raw_bibtex: String,
    pub parse_ok: bool,
    pub parse_errors: Vec<String>,
    pub raw_fields: BTreeMap<String, String>,
    pub normalized_fields: BTreeMap<String, String>,
    pub extracted_ids: ExtractedIds,
    pub stage: String,
    pub existence: ExistenceStatus,
    pub coverage: CoverageStatus,
    pub primary_status: PrimaryStatus,
    #[serde(default)]
    pub eval_bucket: EvaluationBucket,
    #[serde(default)]
    pub adjudicated_by: AdjudicatedBy,
    pub missing_core: Vec<String>,
    pub missing_optional: Vec<String>,
    pub partial_fields: Vec<String>,
    pub incorrect_fields: Vec<String>,
    pub disputed_fields: Vec<String>,
    pub unknown_fields: Vec<String>,
    pub cited_version_id: Option<String>,
    pub preferred_version_id: Option<String>,
    pub formal_version_id: Option<String>,
    pub latest_version_id: Option<String>,
    pub human_choice_id: Option<String>,
    pub review_state: ReviewState,
    pub needs_review: bool,
    pub must_disambiguate: bool,
    pub basis_changed: bool,
    pub version_search_status: String,
    pub reason_codes: Vec<String>,
    pub recommended_actions: Vec<String>,
    pub tags: Vec<String>,
    pub versions: Vec<CandidateVersion>,
    pub version_links: Vec<VersionLinkRecord>,
    pub fields: Vec<FieldComparison>,
    pub conflicts: Vec<ConflictRecord>,
    pub evidence: Vec<EvidenceRecord>,
    pub attempts: Vec<ProviderAttemptLog>,
    #[serde(default)]
    pub errata_state: EntryErrataState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateMemberView {
    pub entry_id: String,
    pub ordinal: usize,
    pub bibkey: String,
    pub title: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroupView {
    pub group_id: String,
    pub group_kind: DuplicateGroupKind,
    pub basis: String,
    pub recommended_keep_entry_id: Option<String>,
    #[serde(default)]
    pub kept_entry_id: Option<String>,
    pub members: Vec<DuplicateMemberView>,
    pub field_diffs: BTreeMap<String, Vec<String>>,
    pub review_state: ReviewState,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunProgressCounts {
    pub total: usize,
    pub queued: usize,
    pub active: usize,
    pub retry_wait: usize,
    pub processed: usize,
    pub cancelled: usize,
    pub scanned_blocks: usize,
    pub directive_count: usize,
    pub paper_count: usize,
    pub other_resource_count: usize,
    pub parse_error_count: usize,
    pub duplicate_key_count: usize,
    pub primary_status_counts: BTreeMap<String, usize>,
    #[serde(default)]
    pub eval_bucket_counts: BTreeMap<String, usize>,
    #[serde(default)]
    pub adjudicated_by_counts: BTreeMap<String, usize>,
    pub tag_counts: BTreeMap<String, usize>,
    pub pending_review_entries: usize,
    pub same_version_dup_groups: usize,
    pub same_version_dup_entries: usize,
    pub reducible_entries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenSourceConfig {
    pub requested_sources: Vec<String>,
    pub effective_sources: Vec<String>,
    pub skipped_sources: Vec<String>,
    pub skip_reasons: BTreeMap<String, String>,
    pub fallback_policy: String,
    pub use_historical_cache: bool,
    pub rules_version: String,
    pub index_versions: BTreeMap<String, String>,
    #[serde(default)]
    pub required_fields: Option<Vec<String>>,
    #[serde(default)]
    pub enable_llm_assist: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmSettingsView {
    pub enabled_by_default: bool,
    pub base_url: String,
    pub model: String,
    pub has_api_key: bool,
    pub key_fingerprint: Option<String>,
    pub credential_state: CredentialState,
    pub last_test_at: Option<String>,
    pub last_test_message: Option<String>,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveLlmSettingsRequest {
    pub enabled_by_default: bool,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub clear_api_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOverview {
    pub run_id: String,
    pub parent_run_id: Option<String>,
    pub is_sample: bool,
    pub file_name: String,
    pub file_path: Option<String>,
    pub file_sha256: String,
    pub file_encoding: String,
    pub status: String,
    pub current_stage: String,
    pub revision: i64,
    pub rules_version: String,
    pub app_version: String,
    pub language: String,
    pub counts: RunProgressCounts,
    pub frozen_sources: Option<FrozenSourceConfig>,
    pub directives: Vec<DirectiveBlock>,
    pub warnings: Vec<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    pub seq: i64,
    pub run_id: String,
    pub revision: i64,
    pub at: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub entry_id: Option<String>,
    pub payload: serde_json::Value,
    pub counts: RunProgressCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReportSnapshot {
    pub overview: RunOverview,
    pub is_partial: bool,
    pub exported_at: String,
    pub scope: String, // "ALL" | "FILTERED"
    pub filter_description: Option<String>,
    pub full_total_entries: usize,
    pub exported_entries_count: usize,
    pub provider_summary: BTreeMap<String, ProviderRunStats>,
    pub entries: Vec<EntryVerificationResult>,
    pub duplicate_groups: Vec<DuplicateGroupView>,
    pub decisions: Vec<HumanDecisionRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderRunStats {
    pub provider: String,
    pub requested: bool,
    pub effective: bool,
    pub skip_reason: Option<String>,
    pub total_requests: usize,
    pub ok_count: usize,
    pub no_match_count: usize,
    pub cache_hit_count: usize,
    pub error_count: usize,
    pub affected_entries: usize,
}
