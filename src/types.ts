export type Language = "zh-CN" | "en-US";

export type SourceRole = "DIRECT" | "REGISTRY" | "INDEX" | "LINK_ONLY";
export type CredentialState =
  | "UNCONFIGURED"
  | "ANONYMOUS_AVAILABLE"
  | "PENDING_VERIFICATION"
  | "VALID"
  | "AUTH_FAILED"
  | "PERMISSION_DENIED"
  | "RATE_LIMITED"
  | "TIMEOUT"
  | "SERVICE_ERROR"
  | "STATUS_UNKNOWN"
  | "DECRYPT_FAILED";

export type PrimaryStatus =
  | "PARSE_ERROR"
  | "CANCELLED"
  | "UNSUPPORTED"
  | "CHECK_FAILED"
  | "REVIEW"
  | "ERROR"
  | "UNVERIFIED"
  | "INCOMPLETE"
  | "UPDATE_AVAILABLE"
  | "PASS";

export type AdjudicatedBy = "RULE" | "LLM" | "HUMAN";

export type EvaluationBucket =
  | "PASS"
  | "FIELD_ISSUE"
  | "FORMAL_UPGRADE"
  | "DUPLICATE"
  | "AMBIGUOUS"
  | "NOT_FOUND"
  | "SYSTEM_ERROR"
  | "VERSION_OR_DUPLICATE";

export interface EntryErrataState {
  handled: boolean;
  mode: string;
  accepted_fields: string[];
  target_version_id?: string | null;
  merged_into_bibkey?: string | null;
  custom_bibtex?: string | null;
  note?: string | null;
  updated_at?: string | null;
}

export type ExistenceStatus =
  | "CONFIRMED"
  | "INDEX_ONLY"
  | "AMBIGUOUS"
  | "NOT_FOUND"
  | "INSUFFICIENT_INPUT"
  | "CHECK_FAILED"
  | "NOT_CHECKED";

export type CoverageStatus = "COMPLETE" | "PARTIAL" | "FAILED" | "NOT_APPLICABLE";

export type FieldStatus =
  | "MATCH"
  | "EQUIVALENT"
  | "MISSING_CORE"
  | "MISSING_OPTIONAL"
  | "INCORRECT"
  | "PARTIAL"
  | "DISPUTED"
  | "UNKNOWN"
  | "NOT_APPLICABLE";

export type ConflictState = "AUTO_RESOLVED" | "OPEN" | "HUMAN_RESOLVED";
export type ReviewState =
  | "NOT_REQUIRED"
  | "PENDING"
  | "ACCEPTED"
  | "KEPT_ORIGINAL"
  | "DEFERRED"
  | "REJECTED";

export type DuplicateGroupKind =
  | "DUPLICATE_BIBKEY"
  | "LOCAL_SUSPECTED"
  | "DUPLICATE_VERSION"
  | "MULTIPLE_VERSIONS"
  | "NEAR_DUPLICATE";

export interface ProviderStatusView {
  provider: string;
  display_name_zh: string;
  display_name_en: string;
  purpose_zh: string;
  purpose_en: string;
  trigger_condition_zh: string;
  trigger_condition_en: string;
  apply_url?: string | null;
  supported_operations: string[];
  access_mode: SourceRole;
  requires_network: boolean;
  requires_key: boolean;
  anonymous_supported: boolean;
  enabled_by_default: boolean;
  user_enabled: boolean;
  credential_state: CredentialState;
  key_fingerprint?: string | null;
  contact_email?: string | null;
  snapshot_version?: string | null;
  last_sync_at?: string | null;
  last_test_at?: string | null;
  last_test_message?: string | null;
  available: boolean;
}

export interface DirectiveBlock {
  kind: string;
  start_line: number;
  end_line: number;
  key?: string | null;
  raw_text: string;
}

export interface RunProgressCounts {
  total: number;
  queued: number;
  active: number;
  retry_wait: number;
  processed: number;
  cancelled: number;
  scanned_blocks: number;
  directive_count: number;
  paper_count: number;
  other_resource_count: number;
  parse_error_count: number;
  duplicate_key_count: number;
  primary_status_counts: Record<string, number>;
  eval_bucket_counts?: Record<string, number>;
  adjudicated_by_counts?: Record<string, number>;
  tag_counts: Record<string, number>;
  pending_review_entries: number;
  same_version_dup_groups: number;
  same_version_dup_entries: number;
  reducible_entries: number;
}

export interface FrozenSourceConfig {
  requested_sources: string[];
  effective_sources: string[];
  skipped_sources: string[];
  skip_reasons: Record<string, string>;
  fallback_policy: string;
  use_historical_cache: boolean;
  rules_version: string;
  index_versions: Record<string, string>;
  required_fields?: string[] | null;
  enable_llm_assist?: boolean;
}

export interface LlmSettingsView {
  enabled_by_default: boolean;
  base_url: string;
  model: string;
  has_api_key: boolean;
  key_fingerprint?: string | null;
  credential_state: CredentialState;
  last_test_at?: string | null;
  last_test_message?: string | null;
  available: boolean;
}

export interface SaveLlmSettingsRequest {
  enabled_by_default: boolean;
  base_url: string;
  model: string;
  api_key?: string | null;
  clear_api_key: boolean;
}

export interface RunOverview {
  run_id: string;
  parent_run_id?: string | null;
  is_sample: boolean;
  file_name: string;
  file_path?: string | null;
  file_sha256: string;
  file_encoding: string;
  status: string;
  current_stage: string;
  revision: number;
  rules_version: string;
  app_version: string;
  language: string;
  counts: RunProgressCounts;
  frozen_sources?: FrozenSourceConfig | null;
  directives: DirectiveBlock[];
  warnings: string[];
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
  updated_at: string;
}

export interface AuthorName {
  raw: string;
  family: string;
  given: string;
  normalized_full: string;
  initials: string;
  is_institution: boolean;
  is_others: boolean;
}

export interface CandidateVersion {
  version_id: string;
  work_id?: string | null;
  version_type: string;
  label: string;
  title: string;
  normalized_title: string;
  authors: AuthorName[];
  year?: number | null;
  date_type?: string | null;
  date_raw?: string | null;
  date_precision: string;
  venue?: string | null;
  track?: string | null;
  volume?: string | null;
  number?: string | null;
  pages?: string | null;
  article_number?: string | null;
  publisher?: string | null;
  doi?: string | null;
  arxiv_id?: string | null;
  arxiv_version?: string | null;
  acl_id?: string | null;
  dblp_key?: string | null;
  openreview_id?: string | null;
  canonical_url?: string | null;
  score: number;
  match_track: string;
  source_role: SourceRole;
  evidence_ids: string[];
}

export interface VersionLinkRecord {
  link_id: string;
  from_version_id: string;
  to_version_id: string;
  relation_type: string;
  auto_linked: boolean;
  reason: string;
  evidence_ids: string[];
}

export interface AuthorDiffItem {
  position: number;
  input_author?: string | null;
  reference_author?: string | null;
  diff_kind: string;
}

export interface FieldComparison {
  field: string;
  raw?: string | null;
  normalized?: string | null;
  reference_value?: string | null;
  preferred_value?: string | null;
  status: FieldStatus;
  severity: "NONE" | "INFO" | "WARNING" | "ERROR";
  author_diffs: AuthorDiffItem[];
  evidence_ids: string[];
  reason: string;
  suggestion?: string | null;
}

export interface ConflictAlternative {
  value: string;
  version_id?: string | null;
  evidence_id: string;
  label?: string | null;
}

export interface ConflictRecord {
  conflict_id: string;
  type: string;
  field: string;
  alternatives: ConflictAlternative[];
  state: ConflictState;
  selected_value?: string | null;
  rule_id: string;
  reason: string;
  created_at: string;
}

export interface EvidenceRecord {
  evidence_id: string;
  provider: string;
  source_role: SourceRole;
  record_id: string;
  record_url?: string | null;
  url_label: string;
  retrieved_at: string;
  link_state: "READ" | "ID_DERIVED" | "ACCESS_LIMITED" | "BROKEN" | "UNCHECKED";
  observed_fields: Record<string, string>;
  origin_upstream?: string | null;
  snapshot_hash: string;
  from_cache: boolean;
}

export interface ProviderAttemptLog {
  attempt_id: string;
  entry_id?: string | null;
  stage: string;
  round: number;
  provider: string;
  operation: string;
  sanitized_query: string;
  status: string;
  http_status?: number | null;
  candidates_count: number;
  from_cache: boolean;
  elapsed_ms: number;
  error_detail?: string | null;
  attempted_at: string;
}

export interface EntryVerificationResult {
  entry_id: string;
  ordinal: number;
  bibkey: string;
  raw_entry_type: string;
  resource_category: string;
  start_line: number;
  end_line: number;
  raw_bibtex: string;
  parse_ok: boolean;
  parse_errors: string[];
  raw_fields: Record<string, string>;
  normalized_fields: Record<string, string>;
  extracted_ids: {
    doi?: string | null;
    extra_dois: string[];
    arxiv_id?: string | null;
    arxiv_version?: string | null;
    acl_id?: string | null;
    dblp_key?: string | null;
    openreview_id?: string | null;
    urls: string[];
    conflicting_ids: string[];
  };
  stage: string;
  existence: ExistenceStatus;
  coverage: CoverageStatus;
  primary_status: PrimaryStatus;
  eval_bucket?: EvaluationBucket;
  adjudicated_by?: AdjudicatedBy;
  missing_core: string[];
  missing_optional: string[];
  partial_fields: string[];
  incorrect_fields: string[];
  disputed_fields: string[];
  unknown_fields: string[];
  cited_version_id?: string | null;
  preferred_version_id?: string | null;
  formal_version_id?: string | null;
  latest_version_id?: string | null;
  human_choice_id?: string | null;
  review_state: ReviewState;
  needs_review: boolean;
  must_disambiguate: boolean;
  basis_changed: boolean;
  version_search_status: string;
  reason_codes: string[];
  recommended_actions: string[];
  tags: string[];
  versions: CandidateVersion[];
  version_links: VersionLinkRecord[];
  fields: FieldComparison[];
  conflicts: ConflictRecord[];
  evidence: EvidenceRecord[];
  attempts: ProviderAttemptLog[];
  errata_state?: EntryErrataState;
}

export interface DuplicateMemberView {
  entry_id: string;
  ordinal: number;
  bibkey: string;
  title: string;
  role: string;
}

export interface DuplicateGroupView {
  group_id: string;
  group_kind: DuplicateGroupKind;
  basis: string;
  recommended_keep_entry_id?: string | null;
  kept_entry_id?: string | null;
  members: DuplicateMemberView[];
  field_diffs: Record<string, string[]>;
  review_state: ReviewState;
}

export interface HumanDecisionRecord {
  decision_id: string;
  revision: number;
  target_type: string;
  target_id: string;
  entry_id?: string | null;
  conflict_id?: string | null;
  action: string;
  actor: string;
  selected_value?: string | null;
  rationale?: string | null;
  undone: boolean;
  created_at: string;
}

export interface RunEvent {
  seq: number;
  run_id: string;
  revision: number;
  at: string;
  type: string;
  entry_id?: string | null;
  payload: Record<string, unknown>;
  counts: RunProgressCounts;
}

export interface ProviderTestResponse {
  provider: string;
  state: CredentialState;
  message_zh: string;
  message_en: string;
  tested_at: string;
}

export interface RevisionSummaryItem {
  revision: number;
  trigger_reason: string;
  created_at: string;
}
