-- BibTrace v2.1 Schema Migration
-- Adds custom required-fields policy, 3-round adjudication provenance (RULE | LLM | HUMAN),
-- 5+1 converged evaluation buckets, and user-level app settings (default required fields & opt-in LLM config).

ALTER TABLE runs ADD COLUMN required_fields_json TEXT;
ALTER TABLE runs ADD COLUMN llm_assist_enabled INTEGER NOT NULL DEFAULT 0;

ALTER TABLE entries ADD COLUMN adjudicated_by TEXT NOT NULL DEFAULT 'RULE';
ALTER TABLE entries ADD COLUMN eval_bucket TEXT NOT NULL DEFAULT 'SYSTEM_ERROR';

CREATE TABLE IF NOT EXISTS app_settings (
    setting_key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_entries_run_bucket ON entries(run_id, eval_bucket);
