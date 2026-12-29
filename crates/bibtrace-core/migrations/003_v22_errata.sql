-- BibTrace v2.2 Stage-3 Interactive Human Errata Schema Migration
-- Adds structured per-entry errata state (field-level acceptance, formal upgrade, candidate selection,
-- deletion, duplicate merge tracking, and direct manual LaTeX/BibTeX override) and duplicate-group keep choice.

ALTER TABLE entries ADD COLUMN errata_state_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE duplicate_groups ADD COLUMN kept_entry_id TEXT;
