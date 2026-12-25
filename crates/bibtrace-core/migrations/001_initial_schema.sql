-- BibTrace v2.0 Core SQLite Schema (19 Tables)
-- Enforces (run_id, ordinal), (run_id, seq), and (run_id, revision) uniqueness invariants.

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    applied_at TEXT NOT NULL,
    checksum TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS provider_settings (
    provider TEXT PRIMARY KEY,
    supported_operations TEXT NOT NULL, -- JSON array: ["lookup_id","search_title","fetch_record","find_versions"]
    venue_ids TEXT NOT NULL,            -- JSON array
    year_range TEXT NOT NULL,           -- e.g. "1950-present"
    access_mode TEXT NOT NULL,          -- DIRECT | REGISTRY | INDEX | LINK_ONLY
    enabled_by_default INTEGER NOT NULL DEFAULT 1,
    user_enabled INTEGER NOT NULL DEFAULT 1,
    anonymous_supported INTEGER NOT NULL DEFAULT 1,
    requires_key INTEGER NOT NULL DEFAULT 0,
    contact_email TEXT,
    last_sync_at TEXT,
    last_success_at TEXT,
    last_test_at TEXT,
    last_test_status TEXT,
    last_test_message TEXT,
    extra_config_json TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS protected_credentials (
    provider TEXT PRIMARY KEY,
    ciphertext BLOB NOT NULL,
    protection_scheme TEXT NOT NULL,    -- "windows_dpapi_current_user" | "macos_keychain_user" | "local_user_sealed"
    key_fingerprint TEXT NOT NULL,      -- Masked hint only e.g. "••••7a9f" (never raw secret)
    credential_state TEXT NOT NULL,     -- VALID | PENDING_VERIFICATION | AUTH_FAILED | PERMISSION_DENIED | DECRYPT_FAILED ...
    updated_at TEXT NOT NULL,
    verified_at TEXT
);

CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY,
    parent_run_id TEXT,
    is_sample INTEGER NOT NULL DEFAULT 0,
    file_name TEXT NOT NULL,
    file_path TEXT,
    file_sha256 TEXT NOT NULL,
    file_encoding TEXT NOT NULL DEFAULT 'UTF-8',
    raw_bytes BLOB NOT NULL,
    status TEXT NOT NULL,               -- IMPORTED | RUNNING | PAUSED | COMPLETED | CANCELLED | FAILED
    current_stage TEXT NOT NULL,
    current_revision INTEGER NOT NULL DEFAULT 1,
    rules_version TEXT NOT NULL,
    app_version TEXT NOT NULL,
    fallback_policy TEXT NOT NULL DEFAULT 'recommended',
    use_historical_cache INTEGER NOT NULL DEFAULT 1,
    language TEXT NOT NULL DEFAULT 'zh-CN',
    -- Conservation counters
    scanned_blocks INTEGER NOT NULL DEFAULT 0,
    directive_count INTEGER NOT NULL DEFAULT 0,
    total_entries INTEGER NOT NULL DEFAULT 0,
    paper_count INTEGER NOT NULL DEFAULT 0,
    other_resource_count INTEGER NOT NULL DEFAULT 0,
    parse_error_count INTEGER NOT NULL DEFAULT 0,
    unparsed_segment_count INTEGER NOT NULL DEFAULT 0,
    duplicate_key_count INTEGER NOT NULL DEFAULT 0,
    queued_count INTEGER NOT NULL DEFAULT 0,
    active_count INTEGER NOT NULL DEFAULT 0,
    retry_wait_count INTEGER NOT NULL DEFAULT 0,
    processed_count INTEGER NOT NULL DEFAULT 0,
    cancelled_count INTEGER NOT NULL DEFAULT 0,
    directives_json TEXT NOT NULL DEFAULT '[]',
    warnings_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run_sources (
    run_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    requested INTEGER NOT NULL,
    effective INTEGER NOT NULL,
    skipped INTEGER NOT NULL DEFAULT 0,
    skip_reason TEXT,
    access_mode TEXT NOT NULL,
    auth_mode TEXT NOT NULL,            -- ANONYMOUS | API_KEY | POLITE_EMAIL | LOCAL_INDEX | NONE
    index_version TEXT,
    frozen_at TEXT NOT NULL,
    PRIMARY KEY (run_id, provider),
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS entries (
    entry_id TEXT PRIMARY KEY,          -- "{run_id}:{ordinal}"
    run_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,           -- 1-based source file order, NEVER keyed by bibkey
    bibkey TEXT NOT NULL,
    raw_entry_type TEXT NOT NULL,
    resource_category TEXT NOT NULL,    -- CONFERENCE_PAPER | JOURNAL_PAPER | PREPRINT | BOOK | ...
    start_line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    raw_bibtex TEXT NOT NULL,
    parse_ok INTEGER NOT NULL DEFAULT 1,
    parse_errors_json TEXT NOT NULL DEFAULT '[]',
    raw_fields_json TEXT NOT NULL DEFAULT '{}',
    normalized_fields_json TEXT NOT NULL DEFAULT '{}',
    extracted_ids_json TEXT NOT NULL DEFAULT '{}',
    stage TEXT NOT NULL DEFAULT 'PARSED',
    existence TEXT NOT NULL DEFAULT 'NOT_CHECKED',
    coverage TEXT NOT NULL DEFAULT 'NOT_APPLICABLE',
    primary_status TEXT NOT NULL DEFAULT 'UNVERIFIED',
    cited_version_id TEXT,
    latest_version_id TEXT,
    formal_version_id TEXT,
    preferred_version_id TEXT,
    human_choice_id TEXT,
    version_search_status TEXT NOT NULL DEFAULT 'NOT_STARTED',
    review_state TEXT NOT NULL DEFAULT 'NOT_REQUIRED',
    needs_review INTEGER NOT NULL DEFAULT 0,
    must_disambiguate INTEGER NOT NULL DEFAULT 0,
    missing_core_json TEXT NOT NULL DEFAULT '[]',
    missing_optional_json TEXT NOT NULL DEFAULT '[]',
    partial_fields_json TEXT NOT NULL DEFAULT '[]',
    incorrect_fields_json TEXT NOT NULL DEFAULT '[]',
    disputed_fields_json TEXT NOT NULL DEFAULT '[]',
    unknown_fields_json TEXT NOT NULL DEFAULT '[]',
    reason_codes_json TEXT NOT NULL DEFAULT '[]',
    recommended_actions_json TEXT NOT NULL DEFAULT '[]',
    tags_json TEXT NOT NULL DEFAULT '[]',
    evidence_Basis_changed INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    UNIQUE (run_id, ordinal),
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_entries_run_status ON entries(run_id, primary_status);
CREATE INDEX IF NOT EXISTS idx_entries_run_bibkey ON entries(run_id, bibkey);

CREATE TABLE IF NOT EXISTS provider_attempts (
    attempt_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    entry_id TEXT,
    stage TEXT NOT NULL,                -- R1_ID | R2_TITLE | R3_EXPAND | R4_VERSION
    round INTEGER NOT NULL DEFAULT 1,
    provider TEXT NOT NULL,
    operation TEXT NOT NULL,
    query_key TEXT NOT NULL,
    sanitized_query TEXT NOT NULL,
    status TEXT NOT NULL,               -- OK | NO_MATCH | RATE_LIMITED | TIMEOUT | ACCESS_DENIED | DISABLED | SKIPPED_BY_USER | UNSUPPORTED | INVALID_RESPONSE
    http_status INTEGER,
    candidates_count INTEGER NOT NULL DEFAULT 0,
    from_cache INTEGER NOT NULL DEFAULT 0,
    elapsed_ms INTEGER NOT NULL DEFAULT 0,
    error_detail TEXT,
    attempted_at TEXT NOT NULL,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_attempts_run_entry ON provider_attempts(run_id, entry_id);

CREATE TABLE IF NOT EXISTS evidence (
    evidence_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    source_role TEXT NOT NULL,          -- DIRECT | REGISTRY | INDEX | LINK_ONLY
    record_id TEXT NOT NULL,
    record_url TEXT,
    url_label TEXT,                     -- PAPER_PAGE | DOI | PREPRINT | DBLP | VOLUME_TOC | MANUAL_SEARCH | NONE
    retrieved_at TEXT NOT NULL,
    link_state TEXT NOT NULL,           -- READ | ID_DERIVED | ACCESS_LIMITED | BROKEN | UNCHECKED
    observed_fields_json TEXT NOT NULL,
    origin_upstream TEXT,               -- Tracks upstream registry to prevent double-counting aggregated metadata
    snapshot_hash TEXT NOT NULL,
    from_cache INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE,
    FOREIGN KEY (entry_id) REFERENCES entries(entry_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_evidence_entry ON evidence(entry_id);

CREATE TABLE IF NOT EXISTS works (
    work_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    canonical_title TEXT NOT NULL,
    normalized_title TEXT NOT NULL,
    primary_authors_json TEXT NOT NULL,
    confidence_path TEXT NOT NULL,      -- PATH_A | PATH_B | INDEX_SUPPORTED | AMBIGUOUS | UNCONFIRMED
    created_at TEXT NOT NULL,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS versions (
    version_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    work_id TEXT,
    version_type TEXT NOT NULL,         -- PREPRINT | SUBMITTED | ACCEPTED_UNPUBLISHED | CONFERENCE_FORMAL | JOURNAL_FORMAL | EXTENDED | WORKSHOP | ERRATUM | RETRACTED | UNKNOWN
    label TEXT NOT NULL,                -- e.g. "arXiv 2018 (v1)", "NAACL 2019 (Main)"
    title TEXT NOT NULL,
    authors_json TEXT NOT NULL,
    year INTEGER,
    date_type TEXT,                     -- online | print | event | issue | submitted | revised
    date_raw TEXT,
    date_precision TEXT,                -- day | month | year | unknown
    venue TEXT,
    track TEXT,                         -- Main | Findings | Workshop | Extended Abstracts | Demo | Journal | ...
    volume TEXT,
    number TEXT,
    pages TEXT,
    article_number TEXT,
    publisher TEXT,
    doi TEXT,
    arxiv_id TEXT,
    arxiv_version TEXT,
    acl_id TEXT,
    dblp_key TEXT,
    openreview_id TEXT,
    canonical_url TEXT,
    score REAL NOT NULL DEFAULT 0.0,
    match_track TEXT NOT NULL,          -- ID_PATH | TITLE_PATH | MERGED | VERSION_CHASE
    evidence_ids_json TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (run_id, entry_id, version_id),
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS version_links (
    link_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    from_version_id TEXT NOT NULL,
    to_version_id TEXT NOT NULL,
    relation_type TEXT NOT NULL,        -- PREPRINT_OF | REVISION_OF | FORMAL_PUBLICATION | EXTENDED_JOURNAL | ERRATUM_FOR | CANDIDATE_ALTERNATIVE
    auto_linked INTEGER NOT NULL DEFAULT 0,
    reason TEXT NOT NULL,
    evidence_ids_json TEXT NOT NULL DEFAULT '[]',
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS comparisons (
    comparison_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    field TEXT NOT NULL,
    raw_value TEXT,
    normalized_value TEXT,
    cited_reference_value TEXT,
    preferred_reference_value TEXT,
    status TEXT NOT NULL,               -- MATCH | EQUIVALENT | MISSING_CORE | MISSING_OPTIONAL | INCORRECT | PARTIAL | DISPUTED | UNKNOWN | NOT_APPLICABLE
    severity TEXT NOT NULL,             -- NONE | INFO | WARNING | ERROR
    author_diffs_json TEXT,             -- Detailed per-person diff for authors
    evidence_ids_json TEXT NOT NULL DEFAULT '[]',
    reason TEXT NOT NULL,
    suggestion TEXT,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE,
    FOREIGN KEY (entry_id) REFERENCES entries(entry_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS conflicts (
    conflict_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    conflict_type TEXT NOT NULL,        -- FORMAL_VERSION_FOUND | MIXED_VERSION | SOURCE_DISAGREEMENT | IDENTIFIER_MISMATCH | ...
    field TEXT NOT NULL,
    alternatives_json TEXT NOT NULL,    -- [{value, version_id, evidence_id, label}]
    state TEXT NOT NULL,                -- AUTO_RESOLVED | OPEN | HUMAN_RESOLVED
    selected_value TEXT,
    rule_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE,
    FOREIGN KEY (entry_id) REFERENCES entries(entry_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS decisions (
    decision_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    target_type TEXT NOT NULL,          -- ENTRY | CONFLICT | DUPLICATE_GROUP
    target_id TEXT NOT NULL,
    entry_id TEXT,
    conflict_id TEXT,
    action TEXT NOT NULL,               -- ACCEPT_RECOMMENDED | KEEP_ORIGINAL | SELECT_VALUE | MARK_DIFFERENT_WORK | DEFER | UNDO | CONFIRM_DUPLICATE | EXCLUDE_DUPLICATE
    actor TEXT NOT NULL DEFAULT 'local_user',
    previous_state_json TEXT NOT NULL,
    new_state_json TEXT NOT NULL,
    selected_value TEXT,
    rationale TEXT,
    evidence_snapshot_hash TEXT,
    undone INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS duplicate_groups (
    group_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    group_kind TEXT NOT NULL,           -- DUPLICATE_BIBKEY | LOCAL_SUSPECTED | DUPLICATE_VERSION | MULTIPLE_VERSIONS | NEAR_DUPLICATE
    basis TEXT NOT NULL,
    recommended_keep_entry_id TEXT,
    field_diffs_json TEXT NOT NULL DEFAULT '{}',
    review_state TEXT NOT NULL DEFAULT 'PENDING',
    created_at TEXT NOT NULL,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS duplicate_members (
    group_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    bibkey TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'MEMBER',
    PRIMARY KEY (group_id, entry_id),
    FOREIGN KEY (group_id) REFERENCES duplicate_groups(group_id) ON DELETE CASCADE,
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS events (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    at TEXT NOT NULL,
    event_type TEXT NOT NULL,
    entry_id TEXT,
    payload_json TEXT NOT NULL,
    counts_json TEXT NOT NULL,
    PRIMARY KEY (run_id, seq),
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS cache (
    cache_key TEXT PRIMARY KEY,         -- "{provider}:{adapter_ver}:{normalized_query}"
    provider TEXT NOT NULL,
    adapter_version TEXT NOT NULL,
    cache_category TEXT NOT NULL,       -- SUCCESS | NO_MATCH | VERSION_SEARCH
    payload_json TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_cache_provider ON cache(provider, expires_at);

CREATE TABLE IF NOT EXISTS report_revisions (
    run_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    trigger_reason TEXT NOT NULL,       -- INITIAL_IMPORT | VERIFICATION_FINISHED | HUMAN_DECISION | RETRY_FAILED | VERSION_REFRESH
    snapshot_json TEXT NOT NULL,        -- Frozen deterministic RunReportSnapshot for UI/PDF/HTML/JSON parity
    created_at TEXT NOT NULL,
    PRIMARY KEY (run_id, revision),
    FOREIGN KEY (run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);
