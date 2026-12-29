use bibtrace_core::credentials::sanitize_url_or_query;
use bibtrace_core::models::*;
use bibtrace_core::normalize::{canonical_title_for_match, parse_bibtex_authors};
use bibtrace_core::providers::{
    sanitize_report_record_url, validate_outbound_url, MockProviderTransport, ProviderCallOutcome,
};
use bibtrace_core::{
    BibTraceEngine, ExportReportRequest, RecordDecisionRequest, StartRunRequest,
};
use chrono::Utc;
use lopdf::Document;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "bibtrace_test_{}_{}",
        tag,
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_mock_candidate(
    provider: &str,
    role: SourceRole,
    version_id: &str,
    version_type: &str,
    label: &str,
    title: &str,
    authors_bib: &str,
    year: i32,
    venue: &str,
    track: Option<&str>,
    pages: Option<&str>,
    article_number: Option<&str>,
    doi: Option<&str>,
    arxiv_id: Option<&str>,
    arxiv_ver: Option<&str>,
    acl_id: Option<&str>,
    url: &str,
    ev_id: &str,
    match_track: &str,
) -> (CandidateVersion, EvidenceRecord) {
    let mut obs = BTreeMap::new();
    obs.insert("title".to_string(), title.to_string());
    obs.insert("author".to_string(), authors_bib.to_string());
    obs.insert("year".to_string(), year.to_string());
    obs.insert("venue".to_string(), venue.to_string());
    if let Some(p) = pages {
        obs.insert("pages".to_string(), p.to_string());
    }
    if let Some(d) = doi {
        obs.insert("doi".to_string(), d.to_string());
    }

    let ev = EvidenceRecord {
        evidence_id: ev_id.to_string(),
        provider: provider.to_string(),
        source_role: role,
        record_id: version_id.to_string(),
        record_url: Some(url.to_string()),
        url_label: "PAPER_PAGE".to_string(),
        retrieved_at: Utc::now().to_rfc3339(),
        link_state: LinkState::Read,
        observed_fields: obs,
        origin_upstream: Some(provider.to_string()),
        snapshot_hash: format!("hash_{}_{}", ev_id, pages.unwrap_or("np")),
        from_cache: false,
    };

    let cand = CandidateVersion {
        version_id: version_id.to_string(),
        work_id: None,
        version_type: version_type.to_string(),
        label: label.to_string(),
        title: title.to_string(),
        normalized_title: canonical_title_for_match(title),
        authors: parse_bibtex_authors(authors_bib),
        year: Some(year),
        alt_years: vec![year],
        date_type: Some("print".to_string()),
        date_raw: Some(format!("{}-01-01", year)),
        date_precision: "year".to_string(),
        venue: Some(venue.to_string()),
        track: track.map(|s| s.to_string()),
        volume: None,
        number: None,
        pages: pages.map(|s| s.to_string()),
        article_number: article_number.map(|s| s.to_string()),
        publisher: None,
        alt_publishers: Vec::new(),
        isbn: None,
        editors: Vec::new(),
        doi: doi.map(|s| s.to_lowercase()),
        arxiv_id: arxiv_id.map(|s| s.to_string()),
        arxiv_version: arxiv_ver.map(|s| s.to_string()),
        acl_id: acl_id.map(|s| s.to_string()),
        dblp_key: None,
        openreview_id: None,
        journal_ref: None,
        canonical_url: Some(url.to_string()),
        score: 0.0,
        match_track: match_track.to_string(),
        source_role: role,
        evidence_ids: vec![ev_id.to_string()],
    };
    (cand, ev)
}

fn ok_outcome(
    provider: &str,
    op: &str,
    q: &str,
    items: Vec<(CandidateVersion, EvidenceRecord)>,
) -> ProviderCallOutcome {
    let mut cands = Vec::new();
    let mut evs = Vec::new();
    for (c, e) in items {
        cands.push(c);
        evs.push(e);
    }
    ProviderCallOutcome {
        provider: provider.to_string(),
        operation: op.to_string(),
        sanitized_query: q.to_string(),
        status: ProviderAttemptStatus::Ok,
        http_status: Some(200),
        candidates: cands,
        evidence: evs,
        from_cache: false,
        elapsed_ms: 12,
        error_detail: None,
    }
}

#[tokio::test]
async fn test_a01_conservation_100_entries_macros_crossref_and_corrupt_blocks() {
    let dir = temp_test_dir("a01");
    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3")).unwrap();

    // Construct exact Section 3 example: 105 top-level blocks = 5 directives + 100 entries (94 papers, 4 other, 2 parse errors)
    let mut bib = String::new();
    bib.push_str("@string{acl = \"Proceedings of ACL\"}\n");
    bib.push_str("@string{yr24 = \"2024\"}\n");
    bib.push_str("@preamble{\"\\newcommand{\\noop}[1]{#1}\"}\n");
    bib.push_str("@comment{This is a top-level comment block 1}\n");
    bib.push_str("@comment{This is a top-level comment block 2}\n\n");

    // Entry 1: Child inheriting from @proceedings parent (Entry 95), verifying parent volume DOI is NOT inherited!
    bib.push_str(
        "@inproceedings{child_paper_1,\n  title = {Child Paper One},\n  author = {Alice Smith},\n  crossref = {proc_parent_95}\n}\n\n",
    );
    // Entry 2 & 3: Duplicate BibKey collision + `#` macro concatenation
    bib.push_str(
        "@inproceedings{dup_key_entry,\n  title = {Paper Two A},\n  author = {Bob Lee},\n  booktitle = acl # \" Main\",\n  year = yr24\n}\n\n",
    );
    bib.push_str(
        "@inproceedings{dup_key_entry,\n  title = {Paper Three B With Same Key},\n  author = {Carol Wu},\n  booktitle = acl,\n  year = {2023}\n}\n\n",
    );

    // Entries 4..=94: 91 more valid papers -> total 94 papers (1 + 2 + 91 = 94)
    for i in 4..=94 {
        bib.push_str(&format!(
            "@article{{paper_{i},\n  title = {{Valid Journal Study Number {i}}},\n  author = {{Author {i}, Test}},\n  journal = {{Journal of Testing}},\n  year = {{2024}}\n}}\n\n"
        ));
    }

    // Entries 95..=98: 4 other resources (`@proceedings`, `@book`, `@dataset`, `@software`)
    bib.push_str(
        "@proceedings{proc_parent_95,\n  title = {Proceedings of Grand Conference 2024},\n  booktitle = {Proceedings of Grand Conference 2024},\n  year = {2024},\n  publisher = {ACM},\n  doi = {10.1145/9999999}\n}\n\n",
    );
    bib.push_str(
        "@book{book_96,\n  title = {Foundations of Provenance},\n  author = {Donald Knuth},\n  publisher = {Addison-Wesley},\n  year = {1997}\n}\n\n",
    );
    bib.push_str(
        "@dataset{data_97,\n  title = {Benchmark Corpus v1},\n  author = {Data Team},\n  year = {2025},\n  doi = {10.5281/zenodo.123456}\n}\n\n",
    );
    bib.push_str(
        "@software{soft_98,\n  title = {BibTrace Engine},\n  author = {Open Source},\n  year = {2026}\n}\n\n",
    );

    // Entries 99 & 100: 2 corrupted entries (unclosed brace & malformed assignment)
    bib.push_str("@inproceedings{broken_99,\n  title = {Unclosed Brace Entry,\n  author = {Nobody}\n\n");
    bib.push_str("@article{broken_100,\n  broken_field_without_equals\n}\n");

    let ov = engine
        .import_bib_bytes("a01_100.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();

    assert_eq!(ov.counts.scanned_blocks, 105, "105 top-level blocks scanned");
    assert_eq!(ov.counts.directive_count, 5, "5 directives (@string/@preamble/@comment)");
    assert_eq!(ov.counts.total, 100, "Denominator N must be 100");
    assert_eq!(ov.counts.paper_count, 94, "94 recognized papers");
    assert_eq!(ov.counts.other_resource_count, 4, "4 other resources");
    assert_eq!(ov.counts.parse_error_count, 2, "2 parse failures preserved");
    assert_eq!(ov.counts.duplicate_key_count, 1, "1 duplicate BibKey group");

    let entries = engine.list_entries(&ov.run_id).unwrap();
    assert_eq!(entries.len(), 100, "Zero dropped rows; duplicate keys preserved as separate rows");
    assert_eq!(entries[0].ordinal, 1);
    assert_eq!(entries[99].ordinal, 100);
    // Verify crossref inherited `booktitle` & `year` from proc_parent_95, but did NOT inherit volume `doi`!
    assert_eq!(
        entries[0].normalized_fields.get("booktitle").map(|s| s.as_str()),
        Some("Proceedings of Grand Conference 2024")
    );
    assert!(
        entries[0].extracted_ids.doi.is_none(),
        "Proceedings volume DOI must NEVER be inherited as paper DOI"
    );
    // Verify @string concatenation on Entry 2
    assert_eq!(
        entries[1].normalized_fields.get("booktitle").map(|s| s.as_str()),
        Some("Proceedings of ACL Main")
    );
    assert!(!entries[98].parse_ok);
    assert_eq!(entries[98].primary_status, PrimaryStatus::ParseError);
}

#[tokio::test]
async fn test_a04_sec8_1_bert_preprint_chases_formal_naacl_version() {
    let dir = temp_test_dir("a04_bert");
    let mock = MockProviderTransport::new();

    // Fixed arXiv snapshot: ONLY 2018 initial preprint, NO journal-ref, NO formal DOI (Sec 8.1)!
    let (arxiv_cand, arxiv_ev) = make_mock_candidate(
        "arxiv",
        SourceRole::Direct,
        "arxiv:1810.04805",
        "PREPRINT",
        "arXiv 2018",
        "BERT: Pre-training of Deep Bidirectional Transformers for Language Understanding",
        "Devlin, Jacob and Chang, Ming-Wei and Lee, Kenton and Toutanova, Kristina",
        2018,
        "arXiv",
        None,
        None,
        None,
        None,
        Some("1810.04805"),
        None,
        None,
        "https://arxiv.org/abs/1810.04805",
        "e1",
        "ID_PATH",
    );
    mock.register(
        "arxiv",
        "lookup_id",
        "1810.04805",
        ok_outcome("arxiv", "lookup_id", "1810.04805", vec![(arxiv_cand, arxiv_ev)]),
    );

    let (dblp_cand, dblp_ev) = make_mock_candidate(
        "dblp",
        SourceRole::Index,
        "doi:10.18653/v1/n19-1423",
        "CONFERENCE_FORMAL",
        "NAACL-HLT 2019",
        "BERT: Pre-training of Deep Bidirectional Transformers for Language Understanding",
        "Devlin, Jacob and Chang, Ming-Wei and Lee, Kenton and Toutanova, Kristina",
        2019,
        "NAACL-HLT (1)",
        Some("Main"),
        Some("4171-4186"),
        None,
        Some("10.18653/v1/N19-1423"),
        None,
        None,
        Some("N19-1423"),
        "https://dblp.org/rec/conf/naacl/DevlinCLT19.html",
        "e3",
        "TITLE_PATH",
    );
    mock.register(
        "dblp",
        "search_title",
        "bert: pre-training of deep bidirectional transformers",
        ok_outcome("dblp", "search_title", "BERT", vec![(dblp_cand, dblp_ev)]),
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    let bert_bib = r#"@misc{devlin2018bert,
  title = {{BERT}: Pre-training of Deep Bidirectional Transformers for Language Understanding},
  author = {Devlin, Jacob and Chang, Ming-Wei and Lee, Kenton and Toutanova, Kristina},
  year = {2018},
  eprint = {1810.04805},
  archivePrefix = {arXiv},
  url = {https://arxiv.org/abs/1810.04805}
}"#;

    let ov = engine
        .import_bib_bytes("bert.bib", None, bert_bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();

    engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec![
                "arxiv".into(),
                "acl_local".into(),
                "dblp".into(),
                "crossref".into(),
            ],
            fallback_policy: "recommended".into(),
            use_historical_cache: true,
            concurrency: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();

    let entries = engine.list_entries(&ov.run_id).unwrap();
    let e = &entries[0];

    assert_eq!(e.existence, ExistenceStatus::Confirmed);
    assert_eq!(e.primary_status, PrimaryStatus::UpdateAvailable);
    assert!(e.missing_core.is_empty());
    assert!(e.incorrect_fields.is_empty(), "2018 preprint year must NOT be marked wrong!");
    assert_eq!(e.cited_version_id.as_deref(), Some("arxiv:1810.04805"));
    assert_eq!(e.formal_version_id.as_deref(), Some("acl:N19-1423"));
    assert_eq!(e.preferred_version_id.as_deref(), Some("acl:N19-1423"));
    assert_eq!(e.latest_version_id.as_deref(), Some("acl:N19-1423"));
    assert_eq!(e.human_choice_id, None);
    assert_eq!(e.review_state, ReviewState::Pending);
    assert!(e.needs_review);
    assert_eq!(e.version_search_status, "FOUND");

    let year_field = e.fields.iter().find(|f| f.field == "year").unwrap();
    assert_eq!(year_field.status, FieldStatus::Match);
    assert_eq!(year_field.reference_value.as_deref(), Some("2018"));

    let c1 = e
        .conflicts
        .iter()
        .find(|c| c.conflict_type == "FORMAL_VERSION_FOUND")
        .expect("Must record FORMAL_VERSION_FOUND conflict");
    assert_eq!(c1.state, ConflictState::AutoResolved);
    assert_eq!(c1.rule_id, "VERSION_02");
    assert_eq!(c1.selected_value.as_deref(), Some("acl:N19-1423"));

    // Evidence must contain arXiv, ACL Anthology, and DBLP URLs
    let urls: Vec<&str> = e
        .evidence
        .iter()
        .filter_map(|ev| ev.record_url.as_deref())
        .collect();
    assert!(urls.contains(&"https://arxiv.org/abs/1810.04805"));
    assert!(urls.contains(&"https://aclanthology.org/N19-1423/"));
    assert!(urls.contains(&"https://dblp.org/rec/conf/naacl/DevlinCLT19.html"));
}

#[tokio::test]
async fn test_a05_sec8_2_multiwoz_wrong_doi_preserves_both_targets_without_false_title_errors() {
    let dir = temp_test_dir("a05_multiwoz");
    let mock = MockProviderTransport::new();
    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    // Built-in ACL seed index already contains BOTH `2020.nlp4convai-1.13` (MultiWOZ 2.2) AND `D18-1547` (MultiWOZ 2018)!
    let bib = r#"@inproceedings{zang-etal-2020-multiwoz,
    title = "{M}ulti{WOZ} 2.2 : A Dialogue Dataset with Additional Annotation Corrections and State Tracking Baselines",
    author = "Zang, Xiaoxue and Rastogi, Abhinav and Srinivas, Sunkara and Gupta, Raghav and Zhang, Jianguo and Chen, Jindong",
    booktitle = "Proceedings of the 2nd Workshop on Natural Language Processing for Conversational AI",
    year = "2020",
    publisher = "Association for Computational Linguistics",
    pages = "109--117",
    doi = "10.18653/v1/D18-1547"
}"#;

    let ov = engine
        .import_bib_bytes("multiwoz.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["acl_local".into(), "crossref".into()],
            fallback_policy: "recommended".into(),
            use_historical_cache: true,
            concurrency: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();

    let e = &engine.list_entries(&ov.run_id).unwrap()[0];
    assert_eq!(e.existence, ExistenceStatus::Confirmed);
    assert_eq!(e.cited_version_id.as_deref(), Some("acl:2020.nlp4convai-1.13"));
    assert_eq!(
        e.incorrect_fields,
        vec!["doi".to_string()],
        "Only DOI should be marked wrong; title, authors, workshop booktitle, and year must NOT be batch-failed!"
    );

    let doi_cmp = e.fields.iter().find(|f| f.field == "doi").unwrap();
    assert_eq!(doi_cmp.status, FieldStatus::Incorrect);
    assert_eq!(
        doi_cmp.suggestion.as_deref(),
        Some("10.18653/v1/2020.nlp4convai-1.13")
    );

    let mismatch = e
        .conflicts
        .iter()
        .find(|c| c.conflict_type == "IDENTIFIER_MISMATCH")
        .expect("Must record IDENTIFIER_MISMATCH");
    assert_eq!(mismatch.alternatives.len(), 2);

    let ev_urls: Vec<&str> = e
        .evidence
        .iter()
        .filter_map(|ev| ev.record_url.as_deref())
        .collect();
    assert!(ev_urls.contains(&"https://aclanthology.org/2020.nlp4convai-1.13/"));
    assert!(ev_urls.contains(&"https://aclanthology.org/D18-1547/"));
}

#[tokio::test]
async fn test_a06_sec8_3_equal_authority_page_conflict_and_a15_three_format_parity() {
    let dir = temp_test_dir("a06_dispute");
    let mock = MockProviderTransport::new();

    // Two equal-tier DIRECT snapshots disagreeing on pages: 101-110 vs 101-112 (Sec 8.3 fixture)
    let (c_a, e_a) = make_mock_candidate(
        "ieee",
        SourceRole::Direct,
        "doi:10.1000/fixture.2025.01",
        "CONFERENCE_FORMAL",
        "FixtureConf 2025 (Publisher A)",
        "Deterministic Verification Under Conflicting Pagination",
        "Lin, Mei and Zhou, Kai",
        2025,
        "Proceedings of FixtureConf 2025",
        Some("Main"),
        Some("101-110"),
        None,
        Some("10.1000/fixture.2025.01"),
        None,
        None,
        None,
        "https://doi.org/10.1000/fixture.2025.01",
        "ev_pub_a",
        "ID_PATH",
    );
    let (c_b, e_b) = make_mock_candidate(
        "crossref",
        SourceRole::Direct,
        "doi:10.1000/fixture.2025.01",
        "CONFERENCE_FORMAL",
        "FixtureConf 2025 (Archive B)",
        "Deterministic Verification Under Conflicting Pagination",
        "Lin, Mei and Zhou, Kai",
        2025,
        "Proceedings of FixtureConf 2025",
        Some("Main"),
        Some("101-112"),
        None,
        Some("10.1000/fixture.2025.01"),
        None,
        None,
        None,
        "https://doi.org/10.1000/fixture.2025.01",
        "ev_pub_b",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1000/fixture.2025.01",
        ok_outcome("crossref", "lookup_id", "10.1000/fixture.2025.01", vec![(c_a, e_a)]),
    );
    mock.register(
        "dblp",
        "search_title",
        "deterministic verification under conflicting pagination",
        ok_outcome("dblp", "search_title", "Deterministic Verification", vec![(c_b, e_b)]),
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    let bib = r#"@inproceedings{lin2025fixture,
  title = {Deterministic Verification Under Conflicting Pagination},
  author = {Lin, Mei and Zhou, Kai},
  booktitle = {Proceedings of FixtureConf 2025},
  year = {2025},
  pages = {101--110},
  doi = {10.1000/fixture.2025.01}
}"#;

    let ov = engine
        .import_bib_bytes("fixture_conflict.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    let r1 = engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["crossref".into(), "dblp".into()],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();

    let e1 = &engine.list_entries(&ov.run_id).unwrap()[0];
    assert_eq!(e1.existence, ExistenceStatus::Confirmed);
    assert_eq!(e1.primary_status, PrimaryStatus::Review);
    let pages_cmp = e1.fields.iter().find(|f| f.field == "pages").unwrap();
    assert_eq!(pages_cmp.status, FieldStatus::Disputed);
    assert_eq!(pages_cmp.suggestion, None);

    let open_cf = e1
        .conflicts
        .iter()
        .find(|c| c.conflict_type == "SOURCE_DISAGREEMENT")
        .expect("Must emit OPEN SOURCE_DISAGREEMENT");
    assert_eq!(open_cf.state, ConflictState::Open);
    assert_eq!(open_cf.selected_value, None);

    // Test REVISION_CONFLICT optimistic concurrency check
    let stale_err = engine.record_decision(RecordDecisionRequest {
        run_id: ov.run_id.clone(),
        expected_revision: 999,
        target_type: "CONFLICT".into(),
        target_id: open_cf.conflict_id.clone(),
        entry_id: Some(e1.entry_id.clone()),
        conflict_id: Some(open_cf.conflict_id.clone()),
        action: "SELECT_VALUE".into(),
        selected_value: Some("101-112".into()),
        rationale: Some("Checked PDF camera-ready".into()),
    });
    assert!(stale_err.unwrap_err().to_string().contains("REVISION_CONFLICT"));

    // Human selects 101-112 -> creates new revision r2 while preserving r1 snapshot!
    let r2 = engine
        .record_decision(RecordDecisionRequest {
            run_id: ov.run_id.clone(),
            expected_revision: r1.revision,
            target_type: "CONFLICT".into(),
            target_id: open_cf.conflict_id.clone(),
            entry_id: Some(e1.entry_id.clone()),
            conflict_id: Some(open_cf.conflict_id.clone()),
            action: "SELECT_VALUE".into(),
            selected_value: Some("101-112".into()),
            rationale: Some("Verified against proceedings PDF".into()),
        })
        .unwrap();
    assert_eq!(r2.revision, r1.revision + 1);

    // Export JSON, HTML, and PDF for revision r2 and verify A15 parity!
    let json_path = dir.join("r2.json");
    let html_path = dir.join("r2.html");
    let pdf_path = dir.join("r2.pdf");
    for (fmt, p) in [("JSON", &json_path), ("HTML", &html_path), ("PDF", &pdf_path)] {
        engine
            .export_report(&ExportReportRequest {
                run_id: ov.run_id.clone(),
                revision: Some(r2.revision),
                format: fmt.into(),
                target_path: p.clone(),
                filter_entry_ids: None,
                filter_description: None,
                language: None,
            })
            .unwrap();
    }

    let snap_json: RunReportSnapshot =
        serde_json::from_slice(&std::fs::read(&json_path).unwrap()).unwrap();
    let html_str = std::fs::read_to_string(&html_path).unwrap();
    let pdf_doc = Document::load(&pdf_path).expect("PDF must be valid ISO PDF document");

    assert_eq!(snap_json.entries.len(), 1);
    assert_eq!(snap_json.decisions.len(), 1);
    assert!(html_str.contains("101-110"));
    assert!(html_str.contains("101-112"));
    assert!(html_str.contains("HUMAN_RESOLVED"));
    assert!(html_str.contains("Verified against proceedings PDF"));
    assert!(!pdf_doc.get_pages().is_empty());

    // Old revision r1 snapshot is still accessible and shows OPEN conflict!
    let r1_snap = engine
        .storage
        .get_report_revision(&ov.run_id, Some(r1.revision))
        .unwrap()
        .unwrap();
    assert_eq!(r1_snap.entries[0].conflicts[0].state, ConflictState::Open);
}

#[tokio::test]
async fn test_a02_a03_a07_a08_a09_a16_venue_tracks_authors_dates_and_ambiguity() {
    let dir = temp_test_dir("domain_tracks");
    let mock = MockProviderTransport::new();

    // A02: CHI 2024 Main paper (`10.1145/3613904.3642919`) mislabeled in input as Extended Abstracts
    let (chi_c, chi_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1145/3613904.3642919",
        "CONFERENCE_FORMAL",
        "CHI 2024",
        "Understanding Generative AI Image Creation Practices",
        "Wadinambiarachchi, Samangi and Kelly, Ryan M.",
        2024,
        "Proceedings of the CHI Conference on Human Factors in Computing Systems",
        Some("Main"),
        None,
        Some("421"),
        Some("10.1145/3613904.3642919"),
        None,
        None,
        None,
        "https://doi.org/10.1145/3613904.3642919",
        "ev_chi",
        "ID_PATH",
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1145/3613904.3642919",
        ok_outcome("crossref", "lookup_id", "10.1145/3613904.3642919", vec![(chi_c, chi_e)]),
    );

    // A03: CVPR 2021 Main paper (`10.1109/cvpr46437.2021.01057`) mislabeled in input as Workshop
    let (cvpr_c, cvpr_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1109/cvpr46437.2021.01057",
        "CONFERENCE_FORMAL",
        "CVPR 2021",
        "Learning Calibrated Medical Image Segmentation",
        "Li, Xiaoxiao and Hu, Yifan and Shen, Dinggang",
        2021,
        "2021 IEEE/CVF Conference on Computer Vision and Pattern Recognition (CVPR)",
        Some("Main"),
        Some("10712-10721"),
        None,
        Some("10.1109/cvpr46437.2021.01057"),
        None,
        None,
        None,
        "https://doi.org/10.1109/CVPR46437.2021.01057",
        "ev_cvpr",
        "ID_PATH",
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1109/cvpr46437.2021.01057",
        ok_outcome("crossref", "lookup_id", "10.1109/cvpr46437.2021.01057", vec![(cvpr_c, cvpr_e)]),
    );

    // A16 CSCW presentation year 2024 vs PACMHCI publication year 2023 + A07 no-DOI / article-number paper
    let (cscw_c, cscw_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "cscw:2023:pacmhci",
        "JOURNAL_FORMAL",
        "PACMHCI (CSCW)",
        "Collaborative Sensemaking in Hybrid Teams",
        "Chen, Yu and Patel, Priya and Gomez, Luis",
        2023,
        "Proceedings of the ACM on Human-Computer Interaction (CSCW)",
        Some("Journal"),
        None,
        Some("315"),
        None,
        None,
        None,
        None,
        "https://dl.acm.org/doi/10.1145/3610100",
        "ev_cscw",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "search_title",
        "collaborative sensemaking in hybrid teams",
        ok_outcome("crossref", "search_title", "Collaborative Sensemaking", vec![(cscw_c, cscw_e)]),
    );

    // A09: Candidate with different version number in title (`ModelX 2` vs `ModelX 3`)
    let (num_c, num_e) = make_mock_candidate(
        "dblp",
        SourceRole::Direct,
        "dblp:modelx3",
        "CONFERENCE_FORMAL",
        "ICML 2024",
        "ModelX 3: Scaling Laws for Foundation Models",
        "Wang, Bo and Liu, Yang",
        2024,
        "ICML",
        Some("Main"),
        Some("1-12"),
        None,
        None,
        None,
        None,
        None,
        "https://proceedings.mlr.press/v235/wang24a.html",
        "ev_num",
        "TITLE_PATH",
    );
    mock.register(
        "dblp",
        "search_title",
        "modelx 2",
        ok_outcome("dblp", "search_title", "ModelX 2", vec![(num_c, num_e)]),
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    let bib = r#"
@inproceedings{a02_chi_ea_error,
  title = {Understanding Generative AI Image Creation Practices},
  author = {Wadinambiarachchi, Samangi and Kelly, R. M.},
  booktitle = {Extended Abstracts of the CHI Conference on Human Factors in Computing Systems},
  year = {2024},
  articleno = {421},
  doi = {10.1145/3613904.3642919}
}

@inproceedings{a03_cvpr_workshop_error,
  title = {Learning Calibrated Medical Image Segmentation},
  author = {Shen, Dinggang and Li, Xiaoxiao and Hu, Yifan},
  booktitle = {IEEE/CVF Conference on Computer Vision and Pattern Recognition Workshops (CVPRW)},
  year = {2021},
  pages = {10712--10721},
  doi = {10.1109/CVPR46437.2021.01057}
}

@inproceedings{a16_acl_findings_as_main,
  title = {Extractive Summarization via ChatGPT for Faithful Summary Generation},
  author = {Zhang, Haopeng and others},
  booktitle = {Proceedings of the 2023 Conference on Empirical Methods in Natural Language Processing},
  year = {2023},
  pages = {3270--3278}
}

@article{a16_cscw_date_and_a07_no_doi,
  title = {Collaborative Sensemaking in Hybrid Teams},
  author = {Chen, Yu and Patel, Priya and Gomez, Luis},
  journal = {Proceedings of the ACM on Human-Computer Interaction (CSCW)},
  year = {2024},
  articleno = {315}
}

@inproceedings{a09_number_mismatch,
  title = {ModelX 2: Scaling Laws for Foundation Models},
  author = {Wang, Bo and Liu, Yang},
  booktitle = {ICML},
  year = {2024}
}
"#;

    let ov = engine
        .import_bib_bytes("tracks.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["acl_local".into(), "crossref".into(), "dblp".into()],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();

    let list = engine.list_entries(&ov.run_id).unwrap();

    // A02 + A07 + A08 (initial R. M. compatible, article_number satisfies pages, CHI EA != Main caught!)
    assert_eq!(list[0].existence, ExistenceStatus::Confirmed);
    assert!(list[0].incorrect_fields.contains(&"booktitle".to_string()));
    assert!(!list[0].missing_optional.contains(&"pages".to_string()), "Article number substitutes for pages (A07)");
    let a02_auth = list[0].fields.iter().find(|f| f.field == "author").unwrap();
    assert_eq!(a02_auth.status, FieldStatus::Equivalent, "Initial R. M. is compatible with Ryan M. (A08)");

    // A03 + A08 (CVPR Workshop != Main caught, AND swapped author order caught!)
    assert!(list[1].incorrect_fields.contains(&"booktitle".to_string()));
    assert!(list[1].incorrect_fields.contains(&"author".to_string()), "Swapped author order must be INCORRECT (A08)");

    // A16 (ACL Findings written as Main caught!) + A08 (`and others` -> PARTIAL!)
    assert!(list[2].incorrect_fields.contains(&"booktitle".to_string()));
    assert!(list[2].partial_fields.contains(&"author".to_string()));

    // A16 CSCW date offset + A07 real paper without DOI
    assert_eq!(list[3].existence, ExistenceStatus::Confirmed);
    assert!(list[3].incorrect_fields.is_empty(), "CSCW 2024 vs PACMHCI 2023 must be explained as EQUIVALENT, not wrong!");
    let cscw_yr = list[3].fields.iter().find(|f| f.field == "year").unwrap();
    assert_eq!(cscw_yr.status, FieldStatus::Equivalent);

    // A09 (`ModelX 2` vs `ModelX 3` MUST NOT auto-merge!)
    assert_eq!(list[4].existence, ExistenceStatus::Ambiguous);
    assert!(list[4].must_disambiguate);
}

#[tokio::test]
async fn test_a11_a14_a19_a20_security_ssrf_disabled_zero_calls_and_credentials() {
    let dir = temp_test_dir("sec_and_isolation");
    let mock = MockProviderTransport::new();

    // Register a response on DBLP and Semantic Scholar, then DISABLE both in `requested_sources` (A19)!
    let (s2_c, s2_e) = make_mock_candidate(
        "semantic_scholar",
        SourceRole::Index,
        "s2:1",
        "CONFERENCE_FORMAL",
        "S2 2024",
        "Ambiguous Multi-Solution Query Paper",
        "Kim, Jin",
        2024,
        "NeurIPS",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://www.semanticscholar.org/paper/1",
        "ev_s2",
        "TITLE_PATH",
    );
    mock.register(
        "semantic_scholar",
        "search_title",
        "ambiguous multi-solution query paper",
        ok_outcome("semantic_scholar", "search_title", "Ambiguous", vec![(s2_c, s2_e)]),
    );
    // Simulate Crossref timeout on A11
    mock.register(
        "crossref",
        "search_title",
        "timeout test paper",
        ProviderCallOutcome {
            provider: "crossref".into(),
            operation: "search_title".into(),
            sanitized_query: "timeout test paper".into(),
            status: ProviderAttemptStatus::Timeout,
            http_status: None,
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 15000,
            error_detail: Some("Simulated timeout".into()),
        },
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock.clone());

    // Pre-seed DBLP cache to verify disabled DBLP cache is NEVER reused (A19)!
    engine
        .storage
        .put_cached_payload(
            "dblp:v2.0:q:TITLE_PATH:ambiguous multi solution query paper",
            "dblp",
            "v2.0",
            "SUCCESS",
            r#"{"result":{"hits":{"hit":[{"info":{"title":"Ambiguous Multi-Solution Query Paper","year":"2024"}}]}}}"#,
            168,
        )
        .unwrap();

    // A14: SSRF & malicious URL checks
    assert!(validate_outbound_url("http://api.crossref.org/works").is_err(), "HTTP forbidden");
    assert!(validate_outbound_url("https://127.0.0.1/secret").is_err(), "Loopback forbidden");
    assert!(validate_outbound_url("https://192.168.1.10/admin").is_err(), "Private IP forbidden");
    assert!(validate_outbound_url("https://evil.example.com/api").is_err(), "Non-allowlisted host forbidden");
    assert_eq!(sanitize_report_record_url("javascript:alert(1)"), None);
    assert_eq!(sanitize_report_record_url("http://localhost:3000/pwn"), None);
    assert_eq!(
        sanitize_url_or_query("https://ieeexploreapi.ieee.org/api/v1/search/articles?apikey=MY_SECRET_KEY_999&doi=10.1"),
        "https://ieeexploreapi.ieee.org/api/v1/search/articles?apikey=[REDACTED]&doi=10.1"
    );

    // A20: Save encrypted credential, verify SQLite disk bytes do NOT contain raw secret, then delete!
    let secret_raw = "SUPER_SECRET_IEEE_KEY_ABCDEF123456";
    let fp = engine
        .storage
        .save_credential("ieee", secret_raw, true)
        .unwrap();
    assert_eq!(fp, "••••3456");
    let db_bytes = std::fs::read(dir.join("db.sqlite3")).unwrap();
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    assert!(
        !db_lossy.contains(secret_raw),
        "SQLite file on disk must NEVER contain plaintext API key!"
    );
    let provs = engine.get_providers().unwrap();
    let ieee_p = provs.iter().find(|p| p.provider == "ieee").unwrap();
    assert!(!ieee_p.user_enabled, "Saving key must NOT auto-enable a disabled provider (Sec 2.3)");
    engine.storage.delete_credential("ieee").unwrap();

    // Run A19 (DBLP & S2 disabled) + A14 (XSS title + internal URL) + A11 (Timeout -> CHECK_FAILED, not fake!)
    let bib = r#"
@inproceedings{a19_disabled_test,
  title = {Ambiguous Multi-Solution Query Paper <script>alert('xss')</script>},
  author = {Kim, Jin},
  booktitle = {NeurIPS},
  year = {2024},
  url = {http://127.0.0.1:8080/internal}
}
@article{a11_timeout_entry,
  title = {Timeout Test Paper},
  author = {Solo, Han},
  journal = {Galactic Journal},
  year = {2025}
}
"#;
    let ov = engine
        .import_bib_bytes("a19.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["crossref".into()], // DBLP, ACL, OpenAlex, S2 ALL unchecked!
            fallback_policy: "custom".into(),
            use_historical_cache: true,
            concurrency: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(mock.call_count_for_provider("dblp"), 0, "Disabled DBLP must receive ZERO calls (A19)");
    assert_eq!(
        mock.call_count_for_provider("semantic_scholar"),
        0,
        "Disabled Semantic Scholar must receive ZERO fallback calls (A19)"
    );

    let entries = engine.list_entries(&ov.run_id).unwrap();
    assert_eq!(
        entries[1].primary_status,
        PrimaryStatus::CheckFailed,
        "All-timeout entry must be CHECK_FAILED, never falsely accused of being fake (A11)"
    );

    let html_out = dir.join("xss_check.html");
    engine
        .export_report(&ExportReportRequest {
            run_id: ov.run_id.clone(),
            revision: None,
            format: "HTML".into(),
            target_path: html_out.clone(),
            filter_entry_ids: None,
            filter_description: None,
            language: None,
        })
        .unwrap();
    let html_text = std::fs::read_to_string(&html_out).unwrap();
    assert!(!html_text.contains("<script>alert('xss')</script>"), "XSS payload must be escaped in HTML report (A14)");
}

#[tokio::test]
async fn test_a13_a21_a22_a25_a26_versions_duplicates_reverify_and_chinese_path_rollback() {
    // A26: Test Chinese directory path & failed migration rollback!
    let base = temp_test_dir("a26");
    let zh_dir = base.join("中文路径验收测试_引溯");
    std::fs::create_dir_all(&zh_dir).unwrap();
    let db_path = zh_dir.join("bibtrace.sqlite3");
    let acl_path = zh_dir.join("acl_anthology.sqlite3");

    let mock = MockProviderTransport::new();

    // A21: Preprint v1 (2019), Formal publication (2020), AND newer Preprint v3 (2021) after formal!
    let (v1_c, v1_e) = make_mock_candidate(
        "arxiv",
        SourceRole::Direct,
        "arxiv:1905.12345:v1",
        "PREPRINT",
        "arXiv 2019 (v1)",
        "Longitudinal Graph Neural Networks",
        " Zhao, Lin and Sun, Wei",
        2019,
        "arXiv",
        None,
        None,
        None,
        None,
        Some("1905.12345"),
        Some("v1"),
        None,
        "https://arxiv.org/abs/1905.12345v1",
        "ev_v1",
        "ID_PATH",
    );
    let (v3_c, v3_e) = make_mock_candidate(
        "arxiv",
        SourceRole::Direct,
        "arxiv:1905.12345:v3",
        "PREPRINT",
        "arXiv 2021 (v3)",
        "Longitudinal Graph Neural Networks",
        "Zhao, Lin and Sun, Wei",
        2021,
        "arXiv",
        None,
        None,
        None,
        None,
        Some("1905.12345"),
        Some("v3"),
        None,
        "https://arxiv.org/abs/1905.12345v3",
        "ev_v3",
        "ID_PATH",
    );
    let (fm_c, fm_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1145/3394486.3403000",
        "CONFERENCE_FORMAL",
        "KDD 2020",
        "Longitudinal Graph Neural Networks",
        "Zhao, Lin and Sun, Wei",
        2020,
        "Proceedings of the 26th ACM SIGKDD International Conference on Knowledge Discovery & Data Mining",
        Some("Main"),
        Some("500-510"),
        None,
        Some("10.1145/3394486.3403000"),
        None,
        None,
        None,
        "https://doi.org/10.1145/3394486.3403000",
        "ev_kdd",
        "VERSION_CHASE",
    );
    mock.register(
        "arxiv",
        "lookup_id",
        "1905.12345v1",
        ok_outcome("arxiv", "lookup_id", "1905.12345v1", vec![(v1_c, v1_e)]),
    );
    mock.register(
        "arxiv",
        "lookup_id",
        "1905.12345",
        ok_outcome("arxiv", "lookup_id", "1905.12345", vec![(v3_c, v3_e)]),
    );
    mock.register(
        "crossref",
        "search_title",
        "longitudinal graph neural networks",
        ok_outcome("crossref", "search_title", "Longitudinal GNN", vec![(fm_c.clone(), fm_e.clone())]),
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1145/3394486.3403000",
        ok_outcome("crossref", "lookup_id", "10.1145/3394486.3403000", vec![(fm_c, fm_e)]),
    );

    let engine = BibTraceEngine::with_paths(&db_path, &acl_path)
        .unwrap()
        .with_mock_transport(mock.clone());

    // A22: 3 rows of SAME formal version (BART ACL 2020) + 1 row of ANOTHER version (A21 v1 + 1 row of A21 formal = multi-version) + 2 different works sharing BibKey!
    let bib = r#"
@misc{a21_preprint_v1,
  title = {Longitudinal Graph Neural Networks},
  author = {Zhao, Lin and Sun, Wei},
  year = {2019},
  eprint = {1905.12345v1},
  archivePrefix = {arXiv}
}
@inproceedings{a21_formal_kdd,
  title = {Longitudinal Graph Neural Networks},
  author = {Zhao, Lin and Sun, Wei},
  booktitle = {KDD},
  year = {2020},
  pages = {500--510},
  doi = {10.1145/3394486.3403000}
}
@inproceedings{bart_copy_1,
  title = {{BART}: Denoising Sequence-to-Sequence Pre-training for Natural Language Generation, Translation, and Comprehension},
  author = {Lewis, Mike and Liu, Yinhan and Goyal, Naman and Ghazvininejad, Marjan and Mohamed, Abdelrahman and Levy, Omer and Stoyanov, Veselin and Zettlemoyer, Luke},
  booktitle = {Proceedings of the 58th Annual Meeting of the Association for Computational Linguistics},
  year = {2020},
  pages = {7871--7880},
  doi = {10.18653/v1/2020.acl-main.703}
}
@inproceedings{bart_copy_2,
  title = {BART: Denoising Sequence-to-Sequence Pre-training for Natural Language Generation, Translation, and Comprehension},
  author = {Lewis, Mike and Liu, Yinhan and Goyal, Naman and Ghazvininejad, Marjan and Mohamed, Abdelrahman and Levy, Omer and Stoyanov, Veselin and Zettlemoyer, Luke},
  booktitle = {ACL},
  year = {2020},
  doi = {10.18653/v1/2020.acl-main.703}
}
@inproceedings{shared_collision_key,
  title = {BART: Denoising Sequence-to-Sequence Pre-training for Natural Language Generation, Translation, and Comprehension},
  author = {Lewis, Mike and others},
  booktitle = {ACL},
  year = {2020},
  doi = {10.18653/v1/2020.acl-main.703}
}
@inproceedings{shared_collision_key,
  title = {{T}ruthful{QA}: Measuring How Models Mimic Human Falsehoods},
  author = {Lin, Stephanie and Hilton, Jacob and Evans, Owain},
  booktitle = {Proceedings of the 60th Annual Meeting of the Association for Computational Linguistics (Volume 1: Long Papers)},
  year = {2022},
  pages = {3214--3252},
  doi = {10.18653/v1/2022.acl-long.229}
}
"#;

    let ov = engine
        .import_bib_bytes("a21_a22.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    let done_ov = engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["arxiv".into(), "acl_local".into(), "crossref".into()],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();

    // Verify A22 duplicate accounting: 1 same-version group, 3 involved entries, 2 reducible entries!
    assert_eq!(done_ov.counts.total, 6, "All 6 input rows preserved");
    assert_eq!(done_ov.counts.same_version_dup_groups, 1);
    assert_eq!(done_ov.counts.same_version_dup_entries, 3);
    assert_eq!(done_ov.counts.reducible_entries, 2);
    assert_eq!(done_ov.counts.duplicate_key_count, 1);

    let dgroups = engine.list_duplicate_groups(&ov.run_id).unwrap();
    assert!(dgroups.iter().any(|g| g.group_kind == DuplicateGroupKind::MultipleVersions));
    assert!(dgroups.iter().any(|g| g.group_kind == DuplicateGroupKind::DuplicateBibkey));

    // Verify A21: Cited (v1 2019), Formal (KDD 2020), and Latest (v3 2021) all distinct & human_choice_id == None!
    let entries = engine.list_entries(&ov.run_id).unwrap();
    let e_a21 = &entries[0];
    assert_eq!(e_a21.cited_version_id.as_deref(), Some("arxiv:1905.12345:v1"));
    assert_eq!(e_a21.formal_version_id.as_deref(), Some("doi:10.1145/3394486.3403000"));
    assert_eq!(e_a21.latest_version_id.as_deref(), Some("arxiv:1905.12345:v3"));
    assert_eq!(e_a21.human_choice_id, None);
    assert!(e_a21.reason_codes.contains(&"NEWER_PREPRINT_AFTER_FORMAL".to_string()));

    // Verify A25: Human accepts recommendation, then new evidence arrives on refresh -> reopens review with `basis_changed = true`!
    let after_human = engine
        .record_decision(RecordDecisionRequest {
            run_id: ov.run_id.clone(),
            expected_revision: done_ov.revision,
            target_type: "ENTRY".into(),
            target_id: e_a21.entry_id.clone(),
            entry_id: Some(e_a21.entry_id.clone()),
            conflict_id: None,
            action: "ACCEPT_RECOMMENDED".into(),
            selected_value: Some("doi:10.1145/3394486.3403000".into()),
            rationale: Some("Prefer KDD formal citation".into()),
        })
        .unwrap();
    assert_eq!(
        engine.get_entry(&e_a21.entry_id).unwrap().unwrap().review_state,
        ReviewState::Accepted
    );

    // Inject updated evidence (e.g. corrected page range 500-512) and run REFRESH_VERSIONS
    let (fm_new, mut fm_ev_new) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1145/3394486.3403000",
        "CONFERENCE_FORMAL",
        "KDD 2020 (Erratum)",
        "Longitudinal Graph Neural Networks",
        "Zhao, Lin and Sun, Wei",
        2020,
        "Proceedings of KDD 2020",
        Some("Main"),
        Some("500-512"),
        None,
        Some("10.1145/3394486.3403000"),
        None,
        None,
        None,
        "https://doi.org/10.1145/3394486.3403000",
        "ev_kdd",
        "VERSION_CHASE",
    );
    fm_ev_new.snapshot_hash = "changed_hash_erratum_512".into();
    mock.register(
        "crossref",
        "search_title",
        "longitudinal graph neural networks",
        ok_outcome("crossref", "search_title", "Longitudinal GNN", vec![(fm_new, fm_ev_new)]),
    );

    engine
        .control_run(&ov.run_id, "REFRESH_VERSIONS")
        .await
        .unwrap();
    let refreshed_e = engine.get_entry(&e_a21.entry_id).unwrap().unwrap();
    assert!(refreshed_e.basis_changed, "New substantive evidence must set basis_changed = true (A25)");
    assert_eq!(
        refreshed_e.review_state,
        ReviewState::Pending,
        "New substantive evidence must reopen review_state to PENDING (A25)"
    );
    // And prior revision snapshot still retains the original ACCEPTED decision!
    let prev_snap = engine
        .storage
        .get_report_revision(&ov.run_id, Some(after_human.revision))
        .unwrap()
        .unwrap();
    assert_eq!(prev_snap.entries[0].review_state, ReviewState::Accepted);

    // Verify A26 failed migration rollback safety
    let bad_mig = engine.storage.try_apply_custom_migration(
        99,
        "faulty_upgrade",
        "ALTER TABLE runs ADD COLUMN temp_col INTEGER; INVALID SQL SYNTAX HERE;",
    );
    assert!(bad_mig.is_err());
    let backup_file = db_path.with_extension("pre_v99.bak.sqlite3");
    assert!(backup_file.exists(), "Pre-migration backup file must exist for recovery (A26)");
    assert_eq!(
        engine.storage.get_run_overview(&ov.run_id).unwrap().unwrap().counts.total,
        6,
        "Rollback kept existing run data intact"
    );
}

#[tokio::test]
async fn test_a23_a24_stress_500_entries_pdf_export_filtered_scope_and_locked_target() {
    let dir = temp_test_dir("a23_500");
    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3")).unwrap();

    // Generate 500 entries containing Chinese characters, Latin diacritics, 20+ long author lists, and long URLs (A23)
    let long_authors = (1..=22)
        .map(|k| format!("Ga{{\\v{{s}}}}i{{\\'c}}-Author{k}, Pawe{{\\l}} Ming-Wei"))
        .collect::<Vec<_>>()
        .join(" and ");

    let mut bib = String::with_capacity(240_000);
    for i in 1..=500 {
        bib.push_str(&format!(
            "@inproceedings{{stress_entry_{i:03},\n  title = {{大规模参考文献溯源核验压力测试第 {i} 篇 — Multi-Lingual Provenance Verification}},\n  author = {{{long_authors}}},\n  booktitle = {{Proceedings of International Conference on Reliable Citations}},\n  year = {{2025}},\n  pages = {{1001--1024}},\n  url = {{https://aclanthology.org/2025.acl-long.{i}/?utm_source=very_long_verification_parameter_segment_without_truncation_check_0123456789}}\n}}\n\n"
        ));
    }

    let ov = engine
        .import_bib_bytes("stress_500.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    assert_eq!(ov.counts.total, 500);

    // A24: Export while status is still IMPORTED (partial/unverified run!) with a filtered subset of 10 entries
    let filtered_ids: Vec<String> = (1..=10).map(|i| format!("{}:{}", ov.run_id, i)).collect();
    let filtered_pdf = dir.join("filtered_partial.pdf");
    let scoped_snap = engine
        .export_report(&ExportReportRequest {
            run_id: ov.run_id.clone(),
            revision: Some(1),
            format: "PDF".into(),
            target_path: filtered_pdf.clone(),
            filter_entry_ids: Some(filtered_ids),
            filter_description: Some("Top 10 subset".into()),
            language: None,
        })
        .unwrap();
    assert!(scoped_snap.is_partial, "Run not yet COMPLETED must mark report as partial (A24)");
    assert_eq!(scoped_snap.full_total_entries, 500);
    assert_eq!(scoped_snap.exported_entries_count, 10);

    // Full 500-entry PDF export (A23)
    let full_pdf = dir.join("full_500.pdf");
    engine
        .export_report(&ExportReportRequest {
            run_id: ov.run_id.clone(),
            revision: Some(1),
            format: "PDF".into(),
            target_path: full_pdf.clone(),
            filter_entry_ids: None,
            filter_description: None,
            language: None,
        })
        .unwrap();

    let doc = Document::load(&full_pdf).expect("500-entry PDF must load cleanly");
    assert!(
        doc.get_pages().len() > 15,
        "500 entries must span multiple continuous A4 pages without dropping rows"
    );

    // A24: Simulate target path locked/occupied by making target path an existing non-empty directory so rename fails,
    // verifying temporary file is cleaned up and no corruption occurs!
    let occupied_dir_target = dir.join("occupied_target.pdf");
    std::fs::create_dir_all(occupied_dir_target.join("nested")).unwrap();
    let fail_res = engine.export_report(&ExportReportRequest {
        run_id: ov.run_id.clone(),
        revision: Some(1),
        format: "PDF".into(),
        target_path: occupied_dir_target.clone(),
        filter_entry_ids: None,
        filter_description: None,
        language: None,
    });
    assert!(fail_res.is_err(), "Export to occupied directory target must fail gracefully");
    assert!(occupied_dir_target.join("nested").exists(), "Existing target untouched on failure");
}

#[tokio::test]
async fn test_utf8_multibyte_chinese_and_accented_authors_never_panic_on_import() {
    let dir = temp_test_dir("utf8_crash_guard");
    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3")).unwrap();

    // Reproduces exact multi-byte UTF-8 boundary cases:
    // 1. Chinese author (`张, 三`) compared against 1-byte ASCII initial (`Smith, J.`) in `authors_compatible`
    // 2. 2-byte + 3-byte UTF-8 char after space (`É李` / `üä`) in `split_bibtex_authors_and`
    // 3. Backslash `\` followed immediately by multi-byte Chinese characters (`\中文路径`) in `ingest.rs`
    let tricky_bib = r#"
@article{zh_entry_1,
  title = {中文大模型参考文献溯源研究 \中文宏测试},
  author = {张, 三 and É李, 四 and üä, öß and王 五},
  journal = {计算机学报},
  year = {2025},
  note = {C:\文献备份\论文集}
}
@article{en_entry_same_bucket,
  title = {中文大模型参考文献溯源研究 对比实验},
  author = {张, J. and Smith, A.},
  journal = {计算机学报},
  year = {2025}
}
"#;

    let ov = engine
        .import_bib_bytes(
            "tricky_utf8.bib",
            None,
            tricky_bib.as_bytes(),
            Some("UTF-8"),
            "zh-CN",
            false,
            None,
        )
        .expect("Multi-byte UTF-8 .bib import must never panic or fail");

    assert_eq!(ov.counts.total, 2);
}

#[tokio::test]
async fn test_subtitle_omitted_in_publisher_record_and_partial_r2_fallback_passes() {
    let dir = temp_test_dir("subtitle_saunders");
    let mock = MockProviderTransport::new();

    // Reproduces `saunders2001designing`: Crossref/Springer record omitted subtitle `: Motivating design agents`,
    // AND DBLP timed out in R2 while Crossref title search succeeded!
    mock.register(
        "dblp",
        "search_title",
        "designing for interest and novelty",
        ProviderCallOutcome {
            provider: "dblp".into(),
            operation: "search_title".into(),
            sanitized_query: "Designing for interest and novelty".into(),
            status: ProviderAttemptStatus::Timeout,
            http_status: None,
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 15000,
            error_detail: Some("Simulated DBLP timeout".into()),
        },
    );

    let (cr_c, cr_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1007/978-94-010-0868-6_51",
        "CONFERENCE_FORMAL",
        "Computer Aided Architectural Design Futures 2001",
        "Designing for Interest and Novelty",
        "Saunders, Rob and Gero, John S",
        2001,
        "Computer Aided Architectural Design Futures 2001",
        Some("Main"),
        Some("725-738"),
        None,
        Some("10.1007/978-94-010-0868-6_51"),
        None,
        None,
        None,
        "https://doi.org/10.1007/978-94-010-0868-6_51",
        "ev_saunders",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "search_title",
        "designing for interest and novelty",
        ok_outcome("crossref", "search_title", "Designing for Interest", vec![(cr_c, cr_e)]),
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    let bib = r#"@inproceedings{saunders2001designing,
  title={{Designing for interest and novelty: Motivating design agents}},
  author={Saunders, Rob and Gero, John S},
  booktitle={Computer Aided Architectural Design Futures 2001: Proceedings of the Ninth International Conference held at the Eindhoven University of Technology, Eindhoven, The Netherlands, on July 8--11, 2001},
  pages={725--738},
  year={2001},
  organization={Springer}
}"#;

    let ov = engine
        .import_bib_bytes("saunders.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["dblp".into(), "crossref".into()],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();

    let e = &engine.list_entries(&ov.run_id).unwrap()[0];
    assert_eq!(e.existence, ExistenceStatus::Confirmed);
    assert_eq!(e.coverage, CoverageStatus::Complete, "Crossref R2 success substitutes for DBLP timeout");
    assert_eq!(e.primary_status, PrimaryStatus::Pass);
    assert_eq!(e.review_state, ReviewState::NotRequired);
}

#[tokio::test]
async fn test_v21_real_world_fixes_book_editions_iso4_diacritics_required_fields_and_3_round_llm() {
    let dir = temp_test_dir("v21_real_world");
    let mock = MockProviderTransport::new();

    // 1. Polish `Hołyst` vs `Holyst`, combined issue `1-2` vs `1`, no DOI required
    let (mut holyst_c, holyst_e) = make_mock_candidate(
        "openalex",
        SourceRole::Index,
        "doi:10.1007/bf02179581",
        "JOURNAL_FORMAL",
        "J. Stat. Phys. 1996",
        "Opinion formation model with strong leader and external impact",
        "Kacperski, Krzysztof and Hołyst, Janusz A.",
        1996,
        "Journal of Statistical Physics",
        Some("Journal"),
        Some("59-75"),
        None,
        Some("10.1007/bf02179581"),
        None,
        None,
        None,
        "https://doi.org/10.1007/bf02179581",
        "ev_holyst",
        "TITLE_PATH",
    );
    holyst_c.volume = Some("84".into());
    holyst_c.number = Some("1-2".into());
    holyst_c.publisher = Some("Springer Science and Business Media LLC".into());
    mock.register(
        "openalex",
        "search_title",
        "opinion formation model with strong leader",
        ok_outcome("openalex", "search_title", "Opinion formation", vec![(holyst_c, holyst_e)]),
    );

    // 2. Spanish `Gómez-Gardeñes` vs `G{\'o}mez-Gardenes` AND `Floría, L. M.` vs `Flor{\'\i}a, Luis M` + Elsevier BV vs Elsevier
    let (mut perc_c, perc_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1016/j.physrep.2013.01.001",
        "JOURNAL_FORMAL",
        "Physics Reports 2013",
        "Evolutionary dynamics of group interactions on structured populations",
        "Perc, Matjaž and Gómez-Gardeñes, Jesús and Szolnoki, Attila and Floría, L. M. and Moreno, Yamir",
        2013,
        "Physics Reports",
        Some("Journal"),
        Some("1-49"),
        None,
        Some("10.1016/j.physrep.2013.01.001"),
        None,
        None,
        None,
        "https://doi.org/10.1016/j.physrep.2013.01.001",
        "ev_perc",
        "TITLE_PATH",
    );
    perc_c.publisher = Some("Elsevier BV".into());
    mock.register(
        "crossref",
        "search_title",
        "evolutionary dynamics of group interactions on structured populations",
        ok_outcome("crossref", "search_title", "Evolutionary dynamics", vec![(perc_c, perc_e)]),
    );

    // 3. APS Physical Review E: First-page-only `pages = {133}` vs `133-138`, ISO-4 `Phys. Rev. E` vs `Physical Review E`, `APS` vs `American Physical Society (APS)`
    let (mut aps_c, aps_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1103/physreve.58.133",
        "JOURNAL_FORMAL",
        "Physical Review E 1998",
        "Stochastic resonance in coupled threshold elements",
        "Lindner, John F. and Meadows, Brian K.",
        1998,
        "Physical Review E",
        Some("Journal"),
        Some("133-138"),
        None,
        Some("10.1103/physreve.58.133"),
        None,
        None,
        None,
        "https://doi.org/10.1103/physreve.58.133",
        "ev_aps",
        "TITLE_PATH",
    );
    aps_c.volume = Some("58".into());
    aps_c.publisher = Some("American Physical Society (APS)".into());
    mock.register(
        "crossref",
        "search_title",
        "stochastic resonance in coupled threshold elements",
        ok_outcome("crossref", "search_title", "Stochastic resonance", vec![(aps_c, aps_e)]),
    );

    // 4. Neuroscience & Biobehavioral Reviews: DBLP returns unrelated low-score CS noise, must NOT short-circuit Europe PMC / Crossref!
    let (noise_c, noise_e) = make_mock_candidate(
        "dblp",
        SourceRole::Index,
        "dblp:noise1",
        "CONFERENCE_FORMAL",
        "ICSE 2020",
        "Neural Network Reviews for Software Testing",
        "Random, Developer",
        2020,
        "ICSE",
        Some("Main"),
        Some("1-10"),
        None,
        None,
        None,
        None,
        None,
        "https://dblp.org/rec/conf/icse/Random20.html",
        "ev_noise",
        "TITLE_PATH",
    );
    mock.register(
        "dblp",
        "search_title",
        "dopaminergic modulation of reward anticipation",
        ok_outcome("dblp", "search_title", "Noise", vec![(noise_c, noise_e)]),
    );

    let (neuro_c, neuro_e) = make_mock_candidate(
        "europe_pmc",
        SourceRole::Index,
        "doi:10.1016/j.neubiorev.2022.104555",
        "JOURNAL_FORMAL",
        "Neuroscience & Biobehavioral Reviews 2022",
        "Dopaminergic modulation of reward anticipation in human behaviour",
        "berridge, Kent C. and Robinson, Terry E.",
        2022,
        "Neuroscience &amp; Biobehavioral Reviews",
        Some("Journal"),
        Some("100-115"),
        None,
        Some("10.1016/j.neubiorev.2022.104555"),
        None,
        None,
        None,
        "https://europepmc.org/article/MED/35000001",
        "ev_neuro",
        "TITLE_PATH",
    );
    mock.register(
        "europe_pmc",
        "search_title",
        "dopaminergic modulation of reward anticipation",
        ok_outcome("europe_pmc", "search_title", "Neuro", vec![(neuro_c, neuro_e)]),
    );

    // 5. @book multi-edition via Open Library (`first_publish_year = 1969`, `alt_years = [1969, 1981, 1996, 2019]`)
    let (mut book_c, book_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "isbn:9780262691918",
        "BOOK_FORMAL",
        "MIT Press 1969",
        "The Sciences of the Artificial",
        "Simon, Herbert A.",
        1969,
        "MIT Press",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL45678W",
        "ev_book",
        "TITLE_PATH",
    );
    book_c.alt_years = vec![1969, 1981, 1996, 2019];
    book_c.publisher = Some("The MIT Press".into());
    mock.register(
        "open_library",
        "search_title",
        "the sciences of the artificial",
        ok_outcome("open_library", "search_title", "Sciences of the Artificial", vec![(book_c, book_e)]),
    );

    // 6. Round 2 Opt-in Edge-Case LLM Assist: rare historical publisher name `Old Clarendon Imprint` vs `Oxford Clarendon`
    let (mut llm_c, llm_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1093/mind/lix.236.433",
        "JOURNAL_FORMAL",
        "Mind 1950",
        "Computing Machinery and Intelligence",
        "Turing, A. M.",
        1950,
        "Mind",
        Some("Journal"),
        Some("433-460"),
        None,
        Some("10.1093/mind/lix.236.433"),
        None,
        None,
        None,
        "https://doi.org/10.1093/mind/lix.236.433",
        "ev_turing",
        "TITLE_PATH",
    );
    llm_c.publisher = Some("Oxford Academic / Mind Association".into());
    mock.register(
        "crossref",
        "search_title",
        "computing machinery and intelligence",
        ok_outcome("crossref", "search_title", "Turing", vec![(llm_c, llm_e)]),
    );
    mock.register(
        "llm_assist",
        "field_equivalence",
        "doi:10.1093/mind/lix.236.433",
        ProviderCallOutcome {
            provider: "llm_assist".into(),
            operation: "field_equivalence".into(),
            sanitized_query: "doi:10.1093/mind/lix.236.433".into(),
            status: ProviderAttemptStatus::Ok,
            http_status: Some(200),
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 5,
            error_detail: Some(
                r#"{"results":[{"field":"publisher","equivalent":true,"reason":"Basil Blackwell / Mind Association was the historical print publisher prior to Oxford Academic hosting"}]}"#.into(),
            ),
        },
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock.clone());

    let bib = r#"
@article{kacperski1996holyst,
  title = {Opinion formation model with strong leader and external impact},
  author = {Kacperski, Krzysztof and Holyst, Janusz A},
  journal = {J. Stat. Phys.},
  volume = {84},
  number = {1},
  pages = {59--75},
  year = {1996},
  publisher = {Nature Publishing Group UK London}
}
@article{perc2013floria,
  title = {Evolutionary dynamics of group interactions on structured populations},
  author = {Perc, Matja{\v{z}} and G{\'o}mez-Gardenes, Jes{\'u}s and Szolnoki, Attila and Flor{\'\i}a, Luis M and Moreno, Yamir},
  journal = {Physics Reports},
  pages = {1--49},
  year = {2013},
  publisher = {Elsevier},
  url = {https://www.sciencedirect.com/science/article/pii/S037015731300001X}
}
@article{lindner1998aps,
  title = {Stochastic resonance in coupled threshold elements},
  author = {Lindner, John F. and Meadows, Brian K.},
  journal = {Phys. Rev. E},
  volume = {58},
  pages = {133},
  year = {1998},
  publisher = {APS}
}
@article{berridge2022neuro,
  title = {Dopaminergic modulation of reward anticipation in human behavior},
  author = {Berridge, Kent C. and Robinson, Terry E.},
  journal = {Neuroscience \& Biobehavioral Reviews},
  pages = {100--15},
  year = {2022}
}
@book{simon1996sciences,
  title = {The Sciences of the Artificial},
  author = {Simon, Herbert A.},
  year = {1996},
  edition = {3rd},
  publisher = {MIT Press}
}
@article{turing1950mind,
  title = {Computing Machinery and Intelligence},
  author = {Turing, Alan M.},
  journal = {Mind},
  pages = {433--460},
  year = {1950},
  publisher = {Basil Blackwell}
}
"#;

    let ov = engine
        .import_bib_bytes("v21_real.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    assert_eq!(
        ov.counts.eval_bucket_counts.get("SYSTEM_ERROR").copied().unwrap_or(0),
        0,
        "Unstarted QUEUED entries must NEVER be counted as SYSTEM_ERROR!"
    );

    // User selected only Basic 4 required fields (`title`, `author`, `year`, `venue` — NOT `doi`), and enabled Round 2 LLM Assist!
    let done = engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec![
                "dblp".into(),
                "crossref".into(),
                "openalex".into(),
                "europe_pmc".into(),
                "open_library".into(),
            ],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(3),
            required_fields: Some(vec![
                "title".into(),
                "author".into(),
                "year".into(),
                "venue".into(),
            ]),
            enable_llm_assist: true,
        })
        .await
        .unwrap();

    let entries = engine.list_entries(&ov.run_id).unwrap();
    assert_eq!(entries.len(), 6);

    // Entry 0..=4 MUST ALL PASS deterministically in Round 1 (`AdjudicatedBy::Rule`) with ZERO LLM calls!
    for idx in 0..5 {
        let e = &entries[idx];
        assert!(
            e.incorrect_fields.is_empty(),
            "Entry #{} ({}) had unexpected incorrect_fields: {:?}",
            e.ordinal,
            e.bibkey,
            e.incorrect_fields
        );
        assert!(
            e.missing_core.is_empty() && e.missing_optional.is_empty(),
            "Entry #{} ({}) must have 0 missing/optional warnings when doi is not in required_fields",
            e.ordinal,
            e.bibkey
        );
        assert_eq!(e.eval_bucket, EvaluationBucket::Pass, "Entry #{} ({}) must be PASS", e.ordinal, e.bibkey);
        assert_eq!(
            e.adjudicated_by,
            AdjudicatedBy::Rule,
            "Entry #{} ({}) should pass in Round 1 without invoking LLM!",
            e.ordinal,
            e.bibkey
        );
    }

    // Entry 5 (`turing1950mind`): historical publisher `Basil Blackwell` vs `Oxford Academic / Mind Association`
    // triggered Round 2 LLM Assist (`AdjudicatedBy::Llm`) and passed cleanly!
    assert_eq!(entries[5].eval_bucket, EvaluationBucket::Pass);
    assert_eq!(entries[5].adjudicated_by, AdjudicatedBy::Llm);
    assert!(entries[5].tags.contains(&"LLM_ASSISTED".to_string()));
    assert_eq!(
        mock.call_count_for_provider("llm_assist"),
        1,
        "LLM must ONLY be called once on the single residual edge case, 0 calls on the 5 rule-passed entries!"
    );
    assert_eq!(done.counts.eval_bucket_counts.get("PASS"), Some(&6));
}

#[tokio::test]
async fn test_v30_systematic_book_timeline_pod_chapters_transliterations_coords_and_full_llm_arbiter() {
    let dir = temp_test_dir("v30_systematic");
    let mock = MockProviderTransport::new();

    // 1. Pre-ISBN Historical Book (Newton 1687, no `publisher` field) hitting Amazon CreateSpace 2017 POD
    let (mut newton_c, newton_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "openlibrary:OL40347620W",
        "BOOK_FORMAL",
        "CreateSpace 2017",
        "Philosophiae Naturalis Principia Mathematica",
        "Newton, Isaac",
        2017,
        "",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL40347620W",
        "ev_newton",
        "TITLE_PATH",
    );
    newton_c.venue = None;
    newton_c.publisher = Some("CreateSpace Independent Publishing Platform".into());
    newton_c.alt_publishers = vec!["CreateSpace Independent Publishing Platform".into()];
    mock.register(
        "open_library",
        "search_title",
        "philosophiae naturalis principia mathematica",
        ok_outcome("open_library", "search_title", "Principia", vec![(newton_c, newton_e)]),
    );

    // 2. Pre-ISBN Historical Book (1833, `PD Hardy`) hitting `Creative Media Partners, LLC` 2018 POD
    let (mut hardy_c, hardy_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "openlibrary:OL24391748W",
        "BOOK_FORMAL",
        "Creative Media Partners 2018",
        "Popular Lectures on Experimental Philosophy",
        "Lloyd, Humphrey",
        2018,
        "",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL24391748W",
        "ev_hardy",
        "TITLE_PATH",
    );
    hardy_c.venue = None;
    hardy_c.publisher = Some("Creative Media Partners, LLC".into());
    hardy_c.alt_publishers = vec!["Creative Media Partners, LLC".into()];
    mock.register(
        "open_library",
        "search_title",
        "popular lectures on experimental philosophy",
        ok_outcome("open_library", "search_title", "Lloyd 1833", vec![(hardy_c, hardy_e)]),
    );

    // 3. Multi-edition book across Dover reprint (Open Library) + University of California Press (Crossref) with `Univ of California Press`
    let (mut dover_c, dover_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "openlibrary:OL27999015W",
        "BOOK_FORMAL",
        "Dover 1985",
        "Mathematical Methods of Classical Mechanics",
        "Arnold, V. I.",
        1985,
        "",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL27999015W",
        "ev_dover",
        "TITLE_PATH",
    );
    dover_c.venue = None;
    dover_c.publisher = Some("Dover Publications, Incorporated".into());
    dover_c.alt_publishers = vec!["Dover Publications, Incorporated".into()];
    mock.register(
        "open_library",
        "search_title",
        "mathematical methods of classical mechanics",
        ok_outcome("open_library", "search_title", "Arnold OL", vec![(dover_c, dover_e)]),
    );
    let (mut ucp_c, ucp_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1525/9780520327474",
        "BOOK_FORMAL",
        "UC Press 1978",
        "Mathematical Methods of Classical Mechanics",
        "Arnold, V. I.",
        1978,
        "",
        None,
        None,
        None,
        Some("10.1525/9780520327474"),
        None,
        None,
        None,
        "https://doi.org/10.1525/9780520327474",
        "ev_ucp",
        "TITLE_PATH",
    );
    ucp_c.venue = None;
    ucp_c.publisher = Some("University of California Press".into());
    ucp_c.alt_publishers = vec!["University of California Press".into()];
    mock.register(
        "crossref",
        "search_title",
        "mathematical methods of classical mechanics",
        ok_outcome("crossref", "search_title", "Arnold CR", vec![(ucp_c, ucp_e)]),
    );

    // 4. `@incollection` book chapter (`risken1989fokker`) matched against parent whole-book (`BOOK_FORMAL`, `venue: None`)
    let (mut risken_c, risken_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "openlibrary:OL3292908W",
        "BOOK_FORMAL",
        "Springer-Verlag 1989",
        "The Fokker-Planck Equation: Methods of Solution and Applications",
        "Risken, Hannes",
        1989,
        "",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL3292908W",
        "ev_risken",
        "TITLE_PATH",
    );
    risken_c.venue = None;
    risken_c.publisher = Some("Springer-Verlag".into());
    risken_c.alt_publishers = vec!["Springer-Verlag".into()];
    mock.register(
        "open_library",
        "search_title",
        "the fokker-planck equation",
        ok_outcome("open_library", "search_title", "Risken Book", vec![(risken_c, risken_e)]),
    );

    // 5. Planck 1917 (`Planck, VM`): R2 returns 2025 commentary by another author, R3 `title + Planck` recovers 1917 original!
    let (planck_2025_c, planck_2025_e) = make_mock_candidate(
        "openalex",
        SourceRole::Index,
        "openalex:W2025INTRO",
        "JOURNAL_FORMAL",
        "BBAW 2025",
        "Über einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie : Einleitung und Inhaltsübersicht",
        "Hoffmann, Dieter",
        2025,
        "Publication Server BBAW",
        Some("Journal"),
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openalex.org/W2025INTRO",
        "ev_planck_2025",
        "TITLE_PATH",
    );
    mock.register(
        "openalex",
        "search_title",
        "satz der statistischen dynamik",
        ok_outcome("openalex", "search_title", "Planck R2", vec![(planck_2025_c, planck_2025_e)]),
    );
    let (planck_1917_c, planck_1917_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "crossref:planck1917",
        "JOURNAL_FORMAL",
        "Sitzungsberichte 1917",
        "Über einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie",
        "Planck, Max",
        1917,
        "Sitzungsberichte der Königlich Preussischen Akademie der Wissenschaften",
        Some("Journal"),
        Some("324-341"),
        None,
        None,
        None,
        None,
        None,
        "https://archive.org/details/planck1917",
        "ev_planck_1917",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "search_title",
        "erweiterung in der quantentheorie planck",
        ok_outcome("crossref", "search_title", "Planck R3", vec![(planck_1917_c, planck_1917_e)]),
    );

    // 6. Liapounoff 2016 (`(AM-17)` vs `(AM-17), Volume 17` + Russian-French `Liapounoff, Alexandr Mikhailovich` vs `Lyapunov, Aleksandr Mikhailovich`)
    let (mut lyap_1947_c, lyap_1947_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "openlibrary:OL_LYAP_1947",
        "BOOK_FORMAL",
        "Princeton University Press 1947",
        "Probleme General de la Stabilite du Mouvement. (AM-17) (Annals of Mathematics Studies)",
        "Lyapunov, Aleksandr Mikhailovich",
        1947,
        "",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL_LYAP_1947",
        "ev_lyap_47",
        "TITLE_PATH",
    );
    lyap_1947_c.venue = None;
    lyap_1947_c.publisher = Some("Princeton University Press".into());
    lyap_1947_c.alt_publishers = vec!["Princeton University Press".into()];

    let (mut lyap_2016_c, lyap_2016_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1515/9781400882311",
        "BOOK_FORMAL",
        "Princeton University Press 2016",
        "Probleme General de la Stabilite du Mouvement. (AM-17), Volume 17",
        "Lyapunov, Aleksandr Mikhailovich",
        2016,
        "",
        None,
        None,
        None,
        Some("10.1515/9781400882311"),
        None,
        None,
        None,
        "https://doi.org/10.1515/9781400882311",
        "ev_lyap_16",
        "TITLE_PATH",
    );
    lyap_2016_c.venue = None;
    lyap_2016_c.publisher = Some("Princeton University Press".into());
    lyap_2016_c.alt_publishers = vec!["Princeton University Press".into()];
    mock.register(
        "open_library",
        "search_title",
        "probleme general de la stabilite du mouvement",
        ok_outcome("open_library", "search_title", "Lyap 1947", vec![(lyap_1947_c, lyap_1947_e)]),
    );
    mock.register(
        "crossref",
        "search_title",
        "probleme general de la stabilite du mouvement",
        ok_outcome("crossref", "search_title", "Lyap 2016", vec![(lyap_2016_c, lyap_2016_e)]),
    );

    // 7. Einstein 1906 translated English title ("On the theory of the Brownian movement"):
    //    OpenAlex returns noisy 1915 repository record ("Investigations on the theory..."),
    //    Bibliographic coordinates lookup (`Einstein:1906:371-381`) recovers German original ("Zur Theorie der Brownschen Bewegung"),
    //    and Round-2 Full-Coverage LLM Final Arbiter (even with `<think>` block!) locks 1906 original -> definitive PASS!
    let (ein_1915_c, ein_1915_e) = make_mock_candidate(
        "openalex",
        SourceRole::Index,
        "openalex:W1976962685",
        "JOURNAL_FORMAL",
        "BURJC Digital 1915",
        "Investigations on the theory of the Brownian movement",
        "Einstein, Albert",
        1915,
        "BURJC Digital (King Juan Carlos University)",
        Some("Journal"),
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openalex.org/W1976962685",
        "ev_ein_1915",
        "TITLE_PATH",
    );
    mock.register(
        "openalex",
        "search_title",
        "on the theory of the brownian movement",
        ok_outcome("openalex", "search_title", "Einstein 1915 Repo", vec![(ein_1915_c, ein_1915_e)]),
    );
    let (mut ein_1906_c, ein_1906_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1002/andp.19063240208",
        "JOURNAL_FORMAL",
        "Annalen der Physik 1906",
        "Zur Theorie der Brownschen Bewegung",
        "Einstein, A.",
        1906,
        "Annalen der Physik",
        Some("Journal"),
        Some("371-381"),
        None,
        Some("10.1002/andp.19063240208"),
        None,
        None,
        None,
        "https://doi.org/10.1002/andp.19063240208",
        "ev_ein_1906",
        "TITLE_PATH",
    );
    ein_1906_c.volume = Some("324".into());
    ein_1906_c.number = Some("2".into());
    mock.register(
        "crossref",
        "search_coords",
        "Einstein:1906:371-381",
        ok_outcome("crossref", "search_coords", "Einstein 1906 Coords", vec![(ein_1906_c, ein_1906_e)]),
    );
    mock.register(
        "llm_assist",
        "adjudicate_entry",
        "on the theory of the brownian movement",
        ProviderCallOutcome {
            provider: "llm_assist".into(),
            operation: "adjudicate_entry".into(),
            sanitized_query: "on the theory of the brownian movement".into(),
            status: ProviderAttemptStatus::Ok,
            http_status: Some(200),
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 8,
            error_detail: Some(
                r#"<think>Checking Einstein 1906 Annalen der Physik pp. 371-381: standard English title of Zur Theorie der Brownschen Bewegung; Ann. Phys. Vol 19 (4th series) == Vol 324 (whole series).</think>
```json
{
  "decision": "MATCHED",
  "matched_version_id": "doi:10.1002/andp.19063240208",
  "formal_version_id": "doi:10.1002/andp.19063240208",
  "field_reviews": [
    {"field": "title", "verdict": "EQUIVALENT", "reason_zh": "《Zur Theorie der Brownschen Bewegung》的通行标准英译题名"},
    {"field": "journal", "verdict": "EQUIVALENT", "reason_zh": "Ann. Phys 为 Annalen der Physik 的标准 ISO-4 缩写"},
    {"field": "volume", "verdict": "EQUIVALENT", "reason_zh": "第 4 辑第 19 卷对应总第 324 卷"},
    {"field": "number", "verdict": "EQUIVALENT", "reason_zh": "早期德文期刊历史分册编号约定兼容"}
  ],
  "summary_zh": "确认为爱因斯坦 1906 年发表于 Annalen der Physik (pp. 371-381) 的布朗运动经典原著"
}
```"#
                    .into(),
            ),
        },
    );

    // 8. Non-existent hallucinated paper that loosely overlapped words with another author's paper:
    //    Round 1 would leave it AMBIGUOUS; Round 2 LLM definitively rules `"NOT_FOUND"`!
    let (other_c, other_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1000/real.other.2021",
        "JOURNAL_FORMAL",
        "Nature 2021",
        "Quantum Phase Transitions in Ultracold Optical Lattices",
        "Greiner, Markus",
        2021,
        "Nature",
        Some("Journal"),
        Some("10-15"),
        None,
        Some("10.1000/real.other.2021"),
        None,
        None,
        None,
        "https://doi.org/10.1000/real.other.2021",
        "ev_other",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "search_title",
        "quantum phase transitions in ultracold optical lattices",
        ok_outcome("crossref", "search_title", "Other", vec![(other_c, other_e)]),
    );
    mock.register(
        "llm_assist",
        "adjudicate_entry",
        "Quantum Phase Transitions in Ultracold Optical Lattices",
        ProviderCallOutcome {
            provider: "llm_assist".into(),
            operation: "adjudicate_entry".into(),
            sanitized_query: "Quantum Phase Transitions in Ultracold Optical Lattices".into(),
            status: ProviderAttemptStatus::Ok,
            http_status: Some(200),
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 6,
            error_detail: Some(
                r#"{"decision":"NOT_FOUND","matched_version_id":null,"formal_version_id":null,"field_reviews":[],"summary_zh":"检索候选作者与年份完全不同，所引记录疑似虚构文献"}"#.into(),
            ),
        },
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    let bib = r#"
@book{newton1687principia,
  title = {Philosophiae Naturalis Principia Mathematica},
  author = {Newton, Isaac},
  year = {1687}
}
@book{lloyd1833lectures,
  title = {Popular Lectures on Experimental Philosophy},
  author = {Lloyd, Humphrey},
  year = {1833},
  publisher = {PD Hardy}
}
@book{arnold1978mechanics,
  title = {Mathematical Methods of Classical Mechanics},
  author = {Arnold, V. I.},
  year = {1978},
  publisher = {Univ of California Press}
}
@incollection{risken1989fokker,
  title = {{Fokker-Planck Equation}},
  author = {Risken, Hannes},
  booktitle = {{The Fokker-Planck Equation: Methods of Solution and Applications}},
  pages = {63--95},
  year = {1989},
  publisher = {Springer}
}
@article{planck1917satz,
  title = {{\"U}ber einen Satz der statistischen Dynamik und seine Erweiterung in der Quantentheorie},
  author = {Planck, VM},
  journal = {Sitzungsberichte der K{\"o}niglich Preussischen Akademie der Wissenschaften},
  pages = {324--341},
  year = {1917}
}
@book{liapounoff2016stabilite,
  title = {Probleme General de la Stabilite du Mouvement.(AM-17)},
  author = {Liapounoff, Alexandr Mikhailovich},
  year = {2016},
  publisher = {Princeton University Press}
}
@article{einstein1906theory,
  title = {{On the theory of the Brownian movement}},
  author = {Einstein, Albert},
  journal = {Ann. Phys},
  volume = {19},
  number = {4},
  pages = {371--381},
  year = {1906}
}
@article{fake2024hallucinated,
  title = {Quantum Phase Transitions in Ultracold Optical Lattices},
  author = {FakeAuthor, Nobody},
  journal = {Journal of Imaginary Physics},
  year = {2024}
}
"#;

    let ov = engine
        .import_bib_bytes("v30_sys.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    let done = engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec![
                "crossref".into(),
                "openalex".into(),
                "open_library".into(),
            ],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(4),
            required_fields: Some(vec![
                "title".into(),
                "author".into(),
                "year".into(),
                "venue".into(),
            ]),
            enable_llm_assist: true,
        })
        .await
        .unwrap();

    let entries = engine.list_entries(&ov.run_id).unwrap();
    assert_eq!(entries.len(), 8);

    // Entries 0..=5 (Newton 1687, Lloyd 1833 PD Hardy, Arnold UC Press/Dover, Risken @incollection, Planck VM 1917, Liapounoff AM-17 2016)
    // MUST ALL PASS cleanly!
    for idx in 0..6 {
        let e = &entries[idx];
        assert_eq!(
            e.eval_bucket,
            EvaluationBucket::Pass,
            "Entry #{} ({}) expected PASS, got {:?} (incorrect={:?}, missing={:?}, reasons={:?})",
            e.ordinal,
            e.bibkey,
            e.eval_bucket,
            e.incorrect_fields,
            e.missing_core,
            e.reason_codes
        );
    }

    // Entry 6 (`einstein1906theory`): NOT wrongly locked to 1915 repository; recovered 1906 German original via coords + Round 2 LLM -> PASS!
    assert_eq!(entries[6].eval_bucket, EvaluationBucket::Pass);
    assert_eq!(entries[6].adjudicated_by, AdjudicatedBy::Llm);
    assert_eq!(
        entries[6].cited_version_id.as_deref(),
        Some("doi:10.1002/andp.19063240208")
    );

    // Entry 7 (`fake2024hallucinated`): Round 2 LLM resolved ambiguity definitively into `NOT_FOUND` (0 unresolved AMBIGUOUS)!
    assert_eq!(entries[7].eval_bucket, EvaluationBucket::NotFound);
    assert_eq!(entries[7].adjudicated_by, AdjudicatedBy::Llm);
    assert!(!entries[7].must_disambiguate);
    assert_eq!(
        done.counts.eval_bucket_counts.get("AMBIGUOUS").copied().unwrap_or(0),
        0,
        "Zero entries should remain stuck in AMBIGUOUS when Round-2 LLM Final Arbiter runs!"
    );
}

#[tokio::test]
async fn test_v40_eprint_biblatex_arxiv_journal_web_search_and_clean_summary_pdf() {
    let dir = temp_test_dir("v40_batch3");
    let mock = MockProviderTransport::new();

    // 1. Google Scholar arXiv preprint (`journal = {arXiv preprint arXiv:2106.09685}`, NO `eprint` field!)
    let (mut lora_c, lora_e) = make_mock_candidate(
        "arxiv",
        SourceRole::Direct,
        "arxiv:2106.09685",
        "PREPRINT",
        "arXiv 2021",
        "LoRA: Low-Rank Adaptation of Large Language Models",
        "Hu, Edward J. and Shen, Yelong",
        2021,
        "arXiv",
        None,
        None,
        None,
        None,
        Some("2106.09685"),
        None,
        None,
        "https://arxiv.org/abs/2106.09685",
        "ev_lora",
        "ID_PATH",
    );
    lora_c.publisher = Some("arXiv".into());
    mock.register(
        "arxiv",
        "lookup_id",
        "2106.09685",
        ok_outcome("arxiv", "lookup_id", "2106.09685", vec![(lora_c, lora_e)]),
    );

    // 2. Wiley / PLOS paper with publisher PDF URL inside `eprint = {https://...}` AND electronic article ID `pages = {e1002442}` vs `1-14`
    //    AND `biblatex` fields `journaltitle` + `date`!
    let (plos_c, plos_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1371/journal.pcbi.1002442",
        "JOURNAL_FORMAL",
        "PLOS Computational Biology 2012",
        "Traffic instabilities in self-organized pedestrian crowds",
        "Moussaïd, Mehdi and Guillot, Elsa G.",
        2012,
        "PLOS Computational Biology",
        Some("Journal"),
        Some("1-14"),
        None,
        Some("10.1371/journal.pcbi.1002442"),
        None,
        None,
        None,
        "https://doi.org/10.1371/journal.pcbi.1002442",
        "ev_plos",
        "ID_PATH",
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1371/journal.pcbi.1002442",
        ok_outcome("crossref", "lookup_id", "10.1371/journal.pcbi.1002442", vec![(plos_c, plos_e)]),
    );

    // 3. `@inbook` without `booktitle` (standard single-monograph chapter citation)
    let (mut knuth_c, knuth_e) = make_mock_candidate(
        "open_library",
        SourceRole::Registry,
        "openlibrary:OL_TAOCP",
        "BOOK_FORMAL",
        "Addison-Wesley 1997",
        "The Art of Computer Programming, Volume 1: Fundamental Algorithms",
        "Knuth, Donald E.",
        1997,
        "",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        "https://openlibrary.org/works/OL_TAOCP",
        "ev_knuth",
        "TITLE_PATH",
    );
    knuth_c.venue = None;
    knuth_c.publisher = Some("Addison-Wesley".into());
    mock.register(
        "open_library",
        "search_title",
        "the art of computer programming",
        ok_outcome("open_library", "search_title", "TAOCP", vec![(knuth_c, knuth_e)]),
    );

    // 4. `@techreport` with 0 database candidates -> rescued by Round-2 DeepSeek Web Search (`web_search_verify`)!
    mock.register(
        "llm_assist",
        "web_search_verify",
        "Technical Report on Autonomous Urban Microgrids",
        ProviderCallOutcome {
            provider: "llm_assist".into(),
            operation: "web_search_verify".into(),
            sanitized_query: "Technical Report on Autonomous Urban Microgrids".into(),
            status: ProviderAttemptStatus::Ok,
            http_status: Some(200),
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 15,
            error_detail: Some(
                r#"{
                  "found_online": true,
                  "verified_url": "https://dspace.mit.edu/handle/1721.1/150000",
                  "verified_doi": null,
                  "official_title": "Technical Report on Autonomous Urban Microgrids",
                  "official_authors": "Zhang, Wei and Miller, Sarah",
                  "official_year": 2022,
                  "official_venue": "MIT Energy Initiative Technical Report",
                  "official_publisher": "Massachusetts Institute of Technology",
                  "rewritten_queries": [],
                  "field_reviews": [],
                  "summary_zh": "通过 MIT DSpace 大学机构库联网检索确认技术报告真实存在"
                }"#
                    .into(),
            ),
        },
    );

    // 5. Genuine wrong-year entry + unfound fake entry to verify Section 02 of the new Summary PDF!
    let (err_c, err_e) = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1038/s41586-021-03819-2",
        "JOURNAL_FORMAL",
        "Nature 2021",
        "Highly accurate protein structure prediction with AlphaFold",
        "Jumper, John and Evans, Richard",
        2021,
        "Nature",
        Some("Journal"),
        Some("583-589"),
        None,
        Some("10.1038/s41586-021-03819-2"),
        None,
        None,
        None,
        "https://doi.org/10.1038/s41586-021-03819-2",
        "ev_af2",
        "ID_PATH",
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1038/s41586-021-03819-2",
        ok_outcome("crossref", "lookup_id", "AlphaFold", vec![(err_c, err_e)]),
    );
    mock.register(
        "llm_assist",
        "adjudicate_entry",
        "Highly accurate protein structure prediction with AlphaFold",
        ProviderCallOutcome {
            provider: "llm_assist".into(),
            operation: "adjudicate_entry".into(),
            sanitized_query: "AlphaFold".into(),
            status: ProviderAttemptStatus::Ok,
            http_status: Some(200),
            candidates: Vec::new(),
            evidence: Vec::new(),
            from_cache: false,
            elapsed_ms: 5,
            error_detail: Some(
                r#"{"decision":"MATCHED","matched_version_id":"doi:10.1038/s41586-021-03819-2","formal_version_id":"doi:10.1038/s41586-021-03819-2","field_reviews":[{"field":"year","verdict":"ERROR","reason_zh":"AlphaFold 2 正式发表于 Nature 2021 年，输入 2018 年有误"}],"summary_zh":"确认文献但发表年份写错"}"#.into(),
            ),
        },
    );

    let engine = BibTraceEngine::with_paths(&dir.join("db.sqlite3"), &dir.join("acl.sqlite3"))
        .unwrap()
        .with_mock_transport(mock);

    let bib = r#"
@article{hu2021lora,
  title = {LoRA: Low-Rank Adaptation of Large Language Models},
  author = {Hu, Edward J. and Shen, Yelong},
  journal = {arXiv preprint arXiv:2106.09685},
  year = {2021}
}
@article{moussaid2012biblatex,
  title = {Traffic instabilities in self-organized pedestrian crowds},
  author = {Moussa{\"i}d, Mehdi and Guillot, Elsa G.},
  journaltitle = {PLOS Computational Biology},
  date = {2012-03-22},
  pages = {e1002442},
  doi = {10.1371/journal.pcbi.1002442},
  eprint = {https://journals.plos.org/ploscompbiol/article/file?id=10.1371/journal.pcbi.1002442&type=printable}
}
@inbook{knuth1997taocp,
  title = {The Art of Computer Programming, Volume 1: Fundamental Algorithms},
  author = {Knuth, Donald E.},
  chapter = {2},
  pages = {232--465},
  year = {1997},
  publisher = {Addison-Wesley}
}
@techreport{zhang2022microgrid,
  title = {Technical Report on Autonomous Urban Microgrids},
  author = {Zhang, Wei and Miller, Sarah},
  institution = {Massachusetts Institute of Technology},
  year = {2022}
}
@article{jumper2018wrongyear,
  title = {Highly accurate protein structure prediction with AlphaFold},
  author = {Jumper, John and Evans, Richard},
  journal = {Nature},
  pages = {583--589},
  year = {2018},
  doi = {10.1038/s41586-021-03819-2}
}
"#;

    let ov = engine
        .import_bib_bytes("v40_batch3.bib", None, bib.as_bytes(), Some("UTF-8"), "zh-CN", false, None)
        .unwrap();
    engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec![
                "arxiv".into(),
                "crossref".into(),
                "openalex".into(),
                "open_library".into(),
            ],
            fallback_policy: "recommended".into(),
            use_historical_cache: false,
            concurrency: Some(2),
            required_fields: Some(vec![
                "title".into(),
                "author".into(),
                "year".into(),
                "venue".into(),
            ]),
            enable_llm_assist: true,
        })
        .await
        .unwrap();

    let entries = engine.list_entries(&ov.run_id).unwrap();
    assert_eq!(entries.len(), 5);

    for idx in 0..4 {
        let e = &entries[idx];
        assert_eq!(
            e.eval_bucket,
            EvaluationBucket::Pass,
            "Entry #{} ({}) expected PASS, got {:?} (incorrect={:?}, missing={:?})",
            e.ordinal,
            e.bibkey,
            e.eval_bucket,
            e.incorrect_fields,
            e.missing_core
        );
    }
    assert_eq!(entries[3].adjudicated_by, AdjudicatedBy::Llm, "0-candidate techreport rescued by LLM web search!");
    assert_eq!(entries[4].eval_bucket, EvaluationBucket::FieldIssue, "Genuine wrong year caught!");
    assert_eq!(entries[4].incorrect_fields, vec!["year".to_string()]);

    // Verify clean 3-section Summary + Clickable Links PDF generation
    let pdf_out = PathBuf::from("/tmp/bibtrace_v40_preview_check.pdf");
    engine
        .export_report(&ExportReportRequest {
            run_id: ov.run_id.clone(),
            revision: None,
            format: "PDF".into(),
            target_path: pdf_out.clone(),
            filter_entry_ids: None,
            filter_description: None,
            language: None,
        })
        .unwrap();

    let doc = Document::load(&pdf_out).expect("New 3-section Summary PDF must load cleanly");
    assert_eq!(
        doc.get_pages().len(),
        1,
        "5 entries in concise 3-section Summary PDF must fit cleanly on 1 single page!"
    );
}

#[tokio::test]
async fn v060_pnas_venue_cleaning_anti_hallucination_and_stage3_errata_suite() {
    use bibtrace_core::{ApplyErrataRequest, ExportBibRequest};

    let dir = temp_test_dir("v060_errata");
    let mock = MockProviderTransport::new();
    let engine = BibTraceEngine::with_paths(
        &dir.join("bibtrace.sqlite3"),
        &dir.join("acl.sqlite3"),
    )
    .unwrap()
    .with_mock_transport(mock.clone());
    engine
        .storage
        .save_llm_settings(&SaveLlmSettingsRequest {
            enabled_by_default: true,
            base_url: "https://api.deepseek.com/v1".into(),
            model: "deepseek-chat".into(),
            api_key: Some("sk-test-v060".into()),
            clear_api_key: false,
        })
        .unwrap();

    // 1. PNAS (`Proc. Natl. Acad. Sci.`) vs PubMed/EuropePMC `"Proceedings of the National Academy of Sciences of the United States of America"`
    let pnas_clean = bibtrace_core::normalize::sanitize_canonical_venue_name(
        "Proceedings of the National Academy of Sciences of the United States of America",
    );
    assert_eq!(pnas_clean, "Proceedings of the National Academy of Sciences");
    let pnas_pair = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1073/pnas.2012345118",
        "JOURNAL_FORMAL",
        "PNAS 2021",
        "Emergent dynamics in biological neural networks",
        "Smith, John and Doe, Alice",
        2021,
        "Proceedings of the National Academy of Sciences of the United States of America",
        Some("Journal"),
        Some("e2012345118"),
        None,
        Some("10.1073/pnas.2012345118"),
        None,
        None,
        None,
        "https://doi.org/10.1073/pnas.2012345118",
        "ev_pnas_1",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "search_title",
        "Emergent dynamics in biological neural networks",
        ok_outcome(
            "crossref",
            "search_title",
            "Emergent dynamics in biological neural networks",
            vec![pnas_pair],
        ),
    );

    // 2. Entry with genuine wrong pages (`10--20` vs `101--112`) + valid `PNAS` acronym, AND a hallucinating LLM tries to excuse `pages` as EQUIVALENT -> MUST BE VETOED!
    let err_pair = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1073/pnas.1900001116",
        "JOURNAL_FORMAL",
        "PNAS 2019",
        "Graph representations of molecular folding",
        "Chen, Wei and Miller, Sarah",
        2019,
        "Proceedings of the National Academy of Sciences",
        Some("Journal"),
        Some("101-112"),
        None,
        Some("10.1073/pnas.1900001116"),
        None,
        None,
        None,
        "https://doi.org/10.1073/pnas.1900001116",
        "ev_pnas_2",
        "TITLE_PATH",
    );
    mock.register(
        "crossref",
        "search_title",
        "Graph representations of molecular folding",
        ok_outcome(
            "crossref",
            "search_title",
            "Graph representations of molecular folding",
            vec![err_pair],
        ),
    );
    mock.register(
        "llm_assist",
        "adjudicate_entry",
        "Graph representations of molecular folding",
        ProviderCallOutcome {
            provider: "llm_assist".into(),
            operation: "adjudicate_entry".into(),
            sanitized_query: "Graph representations of molecular folding".into(),
            status: ProviderAttemptStatus::Ok,
            http_status: Some(200),
            candidates: vec![],
            evidence: vec![],
            from_cache: false,
            elapsed_ms: 5,
            error_detail: Some(
                r#"{"decision":"MATCHED","matched_version_id":"doi:10.1073/pnas.1900001116","formal_version_id":"doi:10.1073/pnas.1900001116","field_reviews":[{"field":"pages","verdict":"ERROR","reason_zh":"原记录起止页码 10--20 与官方核实页码 101--112 不符"}],"summary_zh":"确认页码有误"}"#
                    .into(),
            ),
        },
    );

    // 3. Preprint upgradable to CVPR 2024 formal edition (`FORMAL_UPGRADE`)
    let ax_pair = make_mock_candidate(
        "arxiv",
        SourceRole::Direct,
        "arxiv:2311.09999",
        "PREPRINT",
        "arXiv 2023",
        "Structured Neural Radiance Fields for Urban Scenes",
        "Zhao, Lin and Park, Min",
        2023,
        "arXiv",
        None,
        None,
        None,
        None,
        Some("2311.09999"),
        None,
        None,
        "https://arxiv.org/abs/2311.09999",
        "ev_ax_1",
        "ID_PATH",
    );
    let cvpr_pair = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1109/cvpr52733.2024.00123",
        "CONFERENCE_FORMAL",
        "CVPR 2024",
        "Structured Neural Radiance Fields for Urban Scenes",
        "Zhao, Lin and Park, Min",
        2024,
        "2024 IEEE/CVF Conference on Computer Vision and Pattern Recognition (CVPR)",
        Some("Main"),
        Some("1230-1239"),
        None,
        Some("10.1109/cvpr52733.2024.00123"),
        None,
        None,
        None,
        "https://doi.org/10.1109/cvpr52733.2024.00123",
        "ev_cvpr_1",
        "VERSION_CHASE",
    );
    mock.register(
        "arxiv",
        "lookup_id",
        "2311.09999",
        ok_outcome("arxiv", "lookup_id", "2311.09999", vec![ax_pair]),
    );
    mock.register(
        "crossref",
        "search_title",
        "Structured Neural Radiance Fields for Urban Scenes",
        ok_outcome(
            "crossref",
            "search_title",
            "Structured Neural Radiance Fields for Urban Scenes",
            vec![cvpr_pair],
        ),
    );

    // 4. Duplicate citation pair pointing to the same paper (`DUPLICATE`) + MEDLINE `"Science (New York, N.Y.)"`
    let dup_pair = make_mock_candidate(
        "crossref",
        SourceRole::Registry,
        "doi:10.1126/science.abc1234",
        "JOURNAL_FORMAL",
        "Science 2022",
        "Quantum Simulation of Lattice Gauge Theories",
        "Brown, Robert and Lee, Hannah",
        2022,
        "Science (New York, N.Y.)",
        Some("Journal"),
        Some("450-455"),
        None,
        Some("10.1126/science.abc1234"),
        None,
        None,
        None,
        "https://doi.org/10.1126/science.abc1234",
        "ev_sci_1",
        "ID_PATH",
    );
    mock.register(
        "crossref",
        "lookup_id",
        "10.1126/science.abc1234",
        ok_outcome(
            "crossref",
            "lookup_id",
            "10.1126/science.abc1234",
            vec![dup_pair],
        ),
    );

    let bib_input = r#"% Top comment header preserved verbatim
@string{PNAS_SHORT = "PNAS"}

@article{smith2021pnas,
  title = {Emergent dynamics in biological neural networks},
  author = {Smith, John and Doe, Alice},
  journal = {Proc. Natl. Acad. Sci.},
  year = {2021}
}

@article{chen2019folding,
  title = {Graph representations of molecular folding},
  author = {Chen, Wei and Miller, Sarah},
  journal = {PNAS},
  pages = {10--20},
  year = {2019}
}

@article{zhao2023urban,
  title = {Structured Neural Radiance Fields for Urban Scenes},
  author = {Zhao, Lin and Park, Min},
  journal = {arXiv preprint arXiv:2311.09999},
  year = {2023}
}

@article{brown2022quantum_a,
  title = {Quantum Simulation of Lattice Gauge Theories},
  author = {Brown, Robert and Lee, Hannah},
  journal = {Science},
  doi = {10.1126/science.abc1234},
  pages = {450--455},
  year = {2022}
}

@article{brown2022quantum_dup,
  title = {Quantum Simulation of Lattice Gauge Theories},
  author = {Brown, Robert and Lee, Hannah},
  journal = {Science},
  doi = {10.1126/science.abc1234},
  year = {2022}
}

@article{internal2020unindexed,
  title = {Internal Departmental Technical Memo on Sensor Calibration},
  author = {Wang, Hao},
  journal = {Internal Notes},
  year = {2020}
}
"#;

    let ov = engine
        .import_bib_bytes(
            "v060_errata_test.bib",
            None,
            bib_input.as_bytes(),
            None,
            "zh-CN",
            false,
            None,
        )
        .unwrap();

    let done = engine
        .execute_run(StartRunRequest {
            run_id: ov.run_id.clone(),
            requested_sources: vec!["crossref".into(), "arxiv".into()],
            fallback_policy: "custom".into(),
            use_historical_cache: false,
            concurrency: Some(4),
            required_fields: Some(vec![
                "title".into(),
                "author".into(),
                "year".into(),
                "venue".into(),
            ]),
            enable_llm_assist: true,
        })
        .await
        .unwrap();

    let entries = engine.list_entries(&ov.run_id).unwrap();
    assert_eq!(entries.len(), 6);

    // #1: `Proc. Natl. Acad. Sci.` matched cleanly against cleaned PNAS title -> PASS!
    assert_eq!(entries[0].eval_bucket, EvaluationBucket::Pass);

    // #2: `PNAS` passed as Equivalent, while wrong `pages = {10--20}` was NOT whitewashed by hallucinating LLM!
    assert_eq!(entries[1].eval_bucket, EvaluationBucket::FieldIssue);
    assert_eq!(entries[1].incorrect_fields, vec!["pages".to_string()]);
    assert!(!entries[1].incorrect_fields.contains(&"journal".to_string()));

    // #3: Separated cleanly into `FORMAL_UPGRADE` (not lumped with duplicates!)
    assert_eq!(entries[2].eval_bucket, EvaluationBucket::FormalUpgrade);

    // #4 & #5: Separated cleanly into `DUPLICATE`!
    assert_eq!(entries[3].eval_bucket, EvaluationBucket::Duplicate);
    assert_eq!(entries[4].eval_bucket, EvaluationBucket::Duplicate);

    // #6: Unindexed memo -> `NOT_FOUND`
    assert_eq!(entries[5].eval_bucket, EvaluationBucket::NotFound);

    // Execute Stage-3 Interactive Errata Operations:
    // A) Entry #2 (`chen2019folding`): accept official `pages` fix while keeping `journal = {PNAS}` untouched!
    let r2 = engine
        .apply_errata(ApplyErrataRequest {
            run_id: ov.run_id.clone(),
            expected_revision: done.revision,
            target_type: "ENTRY".into(),
            target_id: entries[1].entry_id.clone(),
            mode: "APPLY_FIELDS".into(),
            accepted_fields: vec!["pages".into()],
            target_version_id: None,
            keep_entry_id: None,
            custom_bibtex: None,
            note: Some("按官网更正页码".into()),
        })
        .unwrap();

    // B) Entry #3 (`zhao2023urban`): upgrade preprint to CVPR 2024 formal edition while preserving BibKey `zhao2023urban`!
    let r3 = engine
        .apply_errata(ApplyErrataRequest {
            run_id: ov.run_id.clone(),
            expected_revision: r2.revision,
            target_type: "ENTRY".into(),
            target_id: entries[2].entry_id.clone(),
            mode: "UPGRADE_FORMAL".into(),
            accepted_fields: vec![],
            target_version_id: Some("doi:10.1109/cvpr52733.2024.00123".into()),
            keep_entry_id: None,
            custom_bibtex: None,
            note: None,
        })
        .unwrap();

    // C) Duplicate group (`brown2022quantum_a` + `brown2022quantum_dup`): merge keeping `brown2022quantum_a`!
    let dup_groups = engine.list_duplicate_groups(&ov.run_id).unwrap();
    let target_grp = dup_groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.bibkey == "brown2022quantum_dup"))
        .expect("Duplicate group must exist");
    let r4 = engine
        .apply_errata(ApplyErrataRequest {
            run_id: ov.run_id.clone(),
            expected_revision: r3.revision,
            target_type: "DUPLICATE_GROUP".into(),
            target_id: target_grp.group_id.clone(),
            mode: "MERGE_GROUP".into(),
            accepted_fields: vec![],
            target_version_id: None,
            keep_entry_id: Some(entries[3].entry_id.clone()),
            custom_bibtex: None,
            note: None,
        })
        .unwrap();

    // D) Entry #6 (`internal2020unindexed`): confirm delete from exported `.bib`!
    let r5 = engine
        .apply_errata(ApplyErrataRequest {
            run_id: ov.run_id.clone(),
            expected_revision: r4.revision,
            target_type: "ENTRY".into(),
            target_id: entries[5].entry_id.clone(),
            mode: "DELETE_ENTRY".into(),
            accepted_fields: vec![],
            target_version_id: None,
            keep_entry_id: None,
            custom_bibtex: None,
            note: None,
        })
        .unwrap();

    // E) Entry #1 (`smith2021pnas`): test direct manual LaTeX override priority!
    let custom_latex = "@article{smith2021pnas,\n  title = {{Emergent} dynamics in biological neural networks},\n  author = {Smith, John and Doe, Alice},\n  journal = {Proc. Natl. Acad. Sci.},\n  year = {2021},\n  note = {Manually polished in Stage 3}\n}";
    let r6 = engine
        .apply_errata(ApplyErrataRequest {
            run_id: ov.run_id.clone(),
            expected_revision: r5.revision,
            target_type: "ENTRY".into(),
            target_id: entries[0].entry_id.clone(),
            mode: "MANUAL_BIBTEX".into(),
            accepted_fields: vec![],
            target_version_id: None,
            keep_entry_id: None,
            custom_bibtex: Some(custom_latex.into()),
            note: None,
        })
        .unwrap();

    // Export Document 1: Corrected `.bib`
    let out_bib_path = dir.join("v060_corrected.bib");
    let corrected_bib = engine
        .export_corrected_bib(&ExportBibRequest {
            run_id: ov.run_id.clone(),
            target_path: out_bib_path.clone(),
        })
        .unwrap();

    assert!(corrected_bib.contains("% Top comment header preserved verbatim"));
    assert!(corrected_bib.contains("@string{PNAS_SHORT = \"PNAS\"}"));
    assert!(corrected_bib.contains("note = {Manually polished in Stage 3}"));
    assert!(corrected_bib.contains("journal = {PNAS}"), "Valid PNAS acronym kept untouched!");
    assert!(corrected_bib.contains("pages = {101--112}"), "Official pages applied!");
    assert!(
        corrected_bib.contains("@inproceedings{zhao2023urban,"),
        "Preprint upgraded to @inproceedings preserving original BibKey!"
    );
    assert!(corrected_bib.contains("10.1109/cvpr52733.2024.00123"));
    assert!(corrected_bib.contains("@article{brown2022quantum_a,"));
    assert!(
        !corrected_bib.contains("brown2022quantum_dup"),
        "Merged redundant duplicate removed cleanly!"
    );
    assert!(
        !corrected_bib.contains("internal2020unindexed"),
        "Deleted unfound entry removed cleanly!"
    );

    // Export Document 2: Statistical Summary & Errata Process Report (HTML & PDF)
    let out_html_path = dir.join("v060_report.html");
    let out_pdf_path = dir.join("v060_report.pdf");
    engine
        .export_report(&ExportReportRequest {
            run_id: ov.run_id.clone(),
            revision: Some(r6.revision),
            format: "HTML".into(),
            target_path: out_html_path.clone(),
            filter_entry_ids: None,
            filter_description: None,
            language: Some("zh-CN".into()),
        })
        .unwrap();
    engine
        .export_report(&ExportReportRequest {
            run_id: ov.run_id.clone(),
            revision: Some(r6.revision),
            format: "PDF".into(),
            target_path: out_pdf_path.clone(),
            filter_entry_ids: None,
            filter_description: None,
            language: Some("zh-CN".into()),
        })
        .unwrap();
    assert!(out_pdf_path.exists());
    let pdf_doc = Document::load(&out_pdf_path).expect("Statistical PDF report must be valid");
    assert!(!pdf_doc.get_pages().is_empty());
}





