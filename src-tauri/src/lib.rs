use bibtrace_core::{
    ApplyErrataRequest, BibTraceEngine, DuplicateGroupView, EntryErrataState,
    EntryVerificationResult, ExportBibRequest, ExportReportRequest, HumanDecisionRecord,
    LlmSettingsView, ProviderStatusView, RecordDecisionRequest, RunEvent, RunOverview,
    RunReportSnapshot, SaveLlmSettingsRequest, StartRunRequest,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{ipc::Channel, State};

pub struct AppState {
    pub engine: BibTraceEngine,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderTestResponse {
    pub provider: String,
    pub state: bibtrace_core::CredentialState,
    pub message_zh: String,
    pub message_en: String,
    pub tested_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RevisionSummaryItem {
    pub revision: i64,
    pub trigger_reason: String,
    pub created_at: String,
}

#[tauri::command]
fn get_providers(state: State<'_, AppState>) -> Result<Vec<ProviderStatusView>, String> {
    state.engine.get_providers().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_defaults(
    state: State<'_, AppState>,
    enabled_providers: Vec<String>,
    crossref_mailto: Option<String>,
) -> Result<Vec<ProviderStatusView>, String> {
    state
        .engine
        .storage
        .save_defaults(&enabled_providers, crossref_mailto.as_deref())
        .map_err(|e| e.to_string())?;
    state.engine.get_providers().map_err(|e| e.to_string())
}

#[tauri::command]
fn reset_defaults(state: State<'_, AppState>) -> Result<Vec<ProviderStatusView>, String> {
    state
        .engine
        .storage
        .reset_recommended_defaults()
        .map_err(|e| e.to_string())?;
    state.engine.get_providers().map_err(|e| e.to_string())
}

#[tauri::command]
async fn test_provider(
    state: State<'_, AppState>,
    provider: String,
    candidate_key: Option<String>,
) -> Result<ProviderTestResponse, String> {
    let res = state
        .engine
        .test_provider(&provider, candidate_key.as_deref())
        .await;
    Ok(ProviderTestResponse {
        provider: res.provider,
        state: res.state,
        message_zh: res.message_zh,
        message_en: res.message_en,
        tested_at: res.tested_at,
    })
}

#[tauri::command]
fn save_credential(
    state: State<'_, AppState>,
    provider: String,
    api_key: String,
    verified: bool,
) -> Result<String, String> {
    // Returns ONLY masked fingerprint (never echoes raw key back to frontend!)
    state
        .engine
        .storage
        .save_credential(&provider, &api_key, verified)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_credential(
    state: State<'_, AppState>,
    provider: String,
) -> Result<Vec<ProviderStatusView>, String> {
    state
        .engine
        .storage
        .delete_credential(&provider)
        .map_err(|e| e.to_string())?;
    state.engine.get_providers().map_err(|e| e.to_string())
}

#[tauri::command]
fn import_bib(
    state: State<'_, AppState>,
    file_path: Option<String>,
    file_name: Option<String>,
    raw_content: Option<String>,
    encoding: Option<String>,
    language: Option<String>,
) -> Result<RunOverview, String> {
    let lang = language.unwrap_or_else(|| "zh-CN".to_string());
    if let Some(p) = file_path {
        state
            .engine
            .import_bib_file(&PathBuf::from(&p), encoding.as_deref(), &lang)
            .map_err(|e| e.to_string())
    } else if let Some(content) = raw_content {
        let name = file_name.unwrap_or_else(|| "imported.bib".to_string());
        state
            .engine
            .import_bib_bytes(
                &name,
                None,
                content.as_bytes(),
                encoding.as_deref(),
                &lang,
                false,
                None,
            )
            .map_err(|e| e.to_string())
    } else {
        Err("Missing file_path or raw_content".to_string())
    }
}

#[tauri::command]
fn import_sample(
    state: State<'_, AppState>,
    language: Option<String>,
) -> Result<RunOverview, String> {
    let lang = language.unwrap_or_else(|| "zh-CN".to_string());
    state
        .engine
        .import_trial_sample(&lang)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn start_run(
    state: State<'_, AppState>,
    req: StartRunRequest,
) -> Result<RunOverview, String> {
    let engine = state.engine.clone();
    let run_id = req.run_id.clone();
    // Spawn async execution so UI receives immediate response and streams progress over `watch_run` Channel
    tokio::spawn(async move {
        let _ = engine.execute_run(req).await;
    });
    state
        .engine
        .storage
        .get_run_overview(&run_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Run not found".to_string())
}

#[tauri::command]
fn clone_run_for_sources(
    state: State<'_, AppState>,
    source_run_id: String,
) -> Result<RunOverview, String> {
    state
        .engine
        .clone_run_for_new_sources(&source_run_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_runs(
    state: State<'_, AppState>,
    include_samples: Option<bool>,
) -> Result<Vec<RunOverview>, String> {
    state
        .engine
        .storage
        .list_runs(include_samples.unwrap_or(false))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_run(state: State<'_, AppState>, run_id: String) -> Result<Option<RunOverview>, String> {
    state
        .engine
        .storage
        .get_run_overview(&run_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_entries(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<Vec<EntryVerificationResult>, String> {
    state.engine.list_entries(&run_id).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_entry(
    state: State<'_, AppState>,
    entry_id: String,
) -> Result<Option<EntryVerificationResult>, String> {
    state.engine.get_entry(&entry_id).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_duplicate_groups(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<Vec<DuplicateGroupView>, String> {
    state
        .engine
        .list_duplicate_groups(&run_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_decisions(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<Vec<HumanDecisionRecord>, String> {
    state
        .engine
        .list_decisions(&run_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_revisions(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<Vec<RevisionSummaryItem>, String> {
    let rows = state
        .engine
        .storage
        .list_revisions(&run_id)
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(revision, trigger_reason, created_at)| RevisionSummaryItem {
            revision,
            trigger_reason,
            created_at,
        })
        .collect())
}

#[tauri::command]
fn get_revision_snapshot(
    state: State<'_, AppState>,
    run_id: String,
    revision: Option<i64>,
) -> Result<Option<RunReportSnapshot>, String> {
    state
        .engine
        .storage
        .get_report_revision(&run_id, revision)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn watch_run(
    state: State<'_, AppState>,
    run_id: String,
    after_seq: i64,
    on_event: Channel<RunEvent>,
) -> Result<i64, String> {
    // 1. Subscribe BEFORE replaying missed events so zero events fall through the gap
    let mut rx = state.engine.events.subscribe();
    let missed = state
        .engine
        .storage
        .list_events_after(&run_id, after_seq)
        .map_err(|e| e.to_string())?;

    let mut high_water = after_seq;
    for ev in missed {
        if ev.seq > high_water {
            high_water = ev.seq;
            if ev.event_type != "source.finished" {
                let _ = on_event.send(ev);
            }
        }
    }

    let rid = run_id.clone();
    tokio::spawn(async move {
        let mut last_sent = high_water;
        while let Ok(ev) = rx.recv().await {
            if ev.run_id != rid || ev.seq <= last_sent {
                continue;
            }
            last_sent = ev.seq;
            if ev.event_type == "source.finished" {
                continue;
            }
            let is_terminal = matches!(
                ev.event_type.as_str(),
                "run.finished" | "run.cancelled" | "run.failed"
            );
            if on_event.send(ev).is_err() || is_terminal {
                break;
            }
        }
    });

    Ok(high_water)
}

#[tauri::command]
async fn control_run(
    state: State<'_, AppState>,
    run_id: String,
    action: String,
) -> Result<RunOverview, String> {
    state
        .engine
        .control_run(&run_id, &action)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn record_decision(
    state: State<'_, AppState>,
    req: RecordDecisionRequest,
) -> Result<RunOverview, String> {
    state
        .engine
        .record_decision(req)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn apply_errata(
    state: State<'_, AppState>,
    req: ApplyErrataRequest,
) -> Result<RunOverview, String> {
    state
        .engine
        .apply_errata(req)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn preview_entry_bibtex(
    state: State<'_, AppState>,
    entry_id: String,
    draft_override: Option<EntryErrataState>,
) -> Result<Option<String>, String> {
    state
        .engine
        .preview_entry_bibtex(&entry_id, draft_override)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn export_corrected_bib(
    state: State<'_, AppState>,
    run_id: String,
    target_path: String,
) -> Result<String, String> {
    let dest = PathBuf::from(&target_path);
    state
        .engine
        .export_corrected_bib(&ExportBibRequest {
            run_id,
            target_path: dest,
        })
        .map(|_| target_path)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn export_report(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    run_id: String,
    revision: Option<i64>,
    format: String,
    target_path: String,
    filter_entry_ids: Option<Vec<String>>,
    filter_description: Option<String>,
    language: Option<String>,
) -> Result<String, String> {
    let dest = PathBuf::from(&target_path);

    // On Windows Desktop, attempt native isolated WebView2 PrintToPdf first (Sec 7.4),
    // falling back seamlessly to our deterministic Unicode Type0 vector PDF engine if headless.
    #[cfg(target_os = "windows")]
    if format.eq_ignore_ascii_case("PDF") {
        if let Ok(()) = try_windows_webview2_print_to_pdf(
            &app,
            &state.engine,
            &run_id,
            revision,
            filter_entry_ids.as_deref(),
            filter_description.clone(),
            language.as_deref(),
            &dest,
        )
        .await
        {
            return Ok(target_path);
        }
    }
    let _ = &app;

    state
        .engine
        .export_report(&ExportReportRequest {
            run_id,
            revision,
            format,
            target_path: dest,
            filter_entry_ids,
            filter_description,
            language,
        })
        .map_err(|e| e.to_string())?;
    Ok(target_path)
}

#[tauri::command]
async fn refresh_index(
    state: State<'_, AppState>,
    from_file_path: Option<String>,
) -> Result<Vec<ProviderStatusView>, String> {
    let custom = match from_file_path {
        Some(p) => Some(std::fs::read(p).map_err(|e| e.to_string())?),
        None => None,
    };
    state
        .engine
        .refresh_acl_index(custom.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    state.engine.get_providers().map_err(|e| e.to_string())
}

#[tauri::command]
fn clear_cache(state: State<'_, AppState>, provider: Option<String>) -> Result<usize, String> {
    state
        .engine
        .storage
        .clear_cache(provider.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_run(state: State<'_, AppState>, run_id: String) -> Result<(), String> {
    state
        .engine
        .storage
        .delete_run(&run_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_required_fields_default(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    state
        .engine
        .storage
        .get_default_required_fields()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_required_fields_default(
    state: State<'_, AppState>,
    fields: Vec<String>,
) -> Result<Vec<String>, String> {
    state
        .engine
        .storage
        .save_default_required_fields(&fields)
        .map_err(|e| e.to_string())?;
    state
        .engine
        .storage
        .get_default_required_fields()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_llm_settings(state: State<'_, AppState>) -> Result<LlmSettingsView, String> {
    state
        .engine
        .storage
        .get_llm_settings()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_llm_settings(
    state: State<'_, AppState>,
    req: SaveLlmSettingsRequest,
) -> Result<LlmSettingsView, String> {
    state
        .engine
        .storage
        .save_llm_settings(&req)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn test_llm(
    state: State<'_, AppState>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
) -> Result<ProviderTestResponse, String> {
    let res = state
        .engine
        .test_llm(base_url.as_deref(), model.as_deref(), api_key.as_deref())
        .await;
    Ok(ProviderTestResponse {
        provider: res.provider,
        state: res.state,
        message_zh: res.message_zh,
        message_en: res.message_en,
        tested_at: res.tested_at,
    })
}

#[cfg(target_os = "windows")]
async fn try_windows_webview2_print_to_pdf(
    app: &tauri::AppHandle,
    engine: &BibTraceEngine,
    run_id: &str,
    revision: Option<i64>,
    filter_entry_ids: Option<&[String]>,
    filter_description: Option<String>,
    language: Option<&str>,
    dest: &std::path::Path,
) -> anyhow::Result<()> {
    use bibtrace_core::report::{atomic_write_export, render_standalone_html, scope_report_snapshot};
    use tauri::{WebviewUrl, WebviewWindowBuilder};
    use webview2_com::PrintToPdfCompletedHandler;
    use windows::core::HSTRING;

    let base_snap = match engine.storage.get_report_revision(run_id, revision)? {
        Some(s) => s,
        None => engine.build_live_snapshot(run_id)?,
    };
    let mut scoped = scope_report_snapshot(&base_snap, filter_entry_ids, filter_description);
    if let Some(lang_override) = language.map(str::trim).filter(|s| !s.is_empty()) {
        scoped.overview.language = lang_override.to_string();
    }
    let print_html = render_standalone_html(&scoped, true)?;

    // Write local temporary offline print HTML (zero external assets, zero business IPC capabilities!)
    let scratch_dir = std::env::temp_dir().join("bibtrace_print");
    std::fs::create_dir_all(&scratch_dir)?;
    let job_id = uuid::Uuid::new_v4().simple().to_string();
    let html_file = scratch_dir.join(format!("report_{}.html", job_id));
    let pdf_tmp = scratch_dir.join(format!("report_{}.pdf", job_id));
    std::fs::write(&html_file, print_html.as_bytes())?;

    let file_url = tauri::Url::from_file_path(&html_file)
        .map_err(|_| anyhow::anyhow!("Invalid temp HTML path"))?;
    let label = format!("pdf_export_{}", &job_id[..8]);

    // Isolated hidden webview (label not granted default capability -> zero business IPC!)
    let win = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(file_url))
        .visible(false)
        .title("BibTrace PDF Export")
        .inner_size(794.0, 1123.0)
        .build()?;

    // Allow DOM & embedded layout to settle
    tokio::time::sleep(std::time::Duration::from_millis(650)).await;

    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    let tx_shared = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let pdf_out_str = pdf_tmp.to_string_lossy().into_owned();

    win.with_webview(move |wv| unsafe {
        if let Ok(core) = wv.controller().CoreWebView2() {
            if let Ok(core7) = windows::core::Interface::cast::<
                webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_7,
            >(&core)
            {
                let hpath = HSTRING::from(&pdf_out_str);
                let tx_cb = tx_shared.clone();
                let handler = PrintToPdfCompletedHandler::create(Box::new(move |hr, ok| {
                    if let Some(sender) = tx_cb.lock().unwrap().take() {
                        let _ = sender.send(hr.is_ok() && ok);
                    }
                    Ok(())
                }));
                let _ = core7.PrintToPdf(&hpath, None, &handler);
                return;
            }
        }
        if let Some(sender) = tx_shared.lock().unwrap().take() {
            let _ = sender.send(false);
        }
    })?;

    let ok = tokio::time::timeout(std::time::Duration::from_secs(20), rx)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or(false);

    let _ = win.close();
    let _ = std::fs::remove_file(&html_file);

    if !ok || !pdf_tmp.exists() {
        let _ = std::fs::remove_file(&pdf_tmp);
        return Err(anyhow::anyhow!("WebView2 PrintToPdf returned false"));
    }

    let pdf_bytes = std::fs::read(&pdf_tmp)?;
    let _ = std::fs::remove_file(&pdf_tmp);
    atomic_write_export(dest, &pdf_bytes, true)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let engine = BibTraceEngine::open_default().expect("Failed to initialize BibTrace SQLite engine");
    let recovery_engine = engine.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .manage(AppState { engine })
        .setup(move |_app| {
            // Resume any interrupted runs persisted prior to app restart (Sec 9.3)
            tauri::async_runtime::spawn(async move {
                let _ = recovery_engine.recover_unfinished_runs().await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_providers,
            save_defaults,
            reset_defaults,
            test_provider,
            save_credential,
            delete_credential,
            import_bib,
            import_sample,
            start_run,
            clone_run_for_sources,
            list_runs,
            get_run,
            list_entries,
            get_entry,
            list_duplicate_groups,
            list_decisions,
            list_revisions,
            get_revision_snapshot,
            watch_run,
            control_run,
            record_decision,
            apply_errata,
            preview_entry_bibtex,
            export_corrected_bib,
            export_report,
            refresh_index,
            clear_cache,
            delete_run,
            get_required_fields_default,
            save_required_fields_default,
            get_llm_settings,
            save_llm_settings,
            test_llm,
        ])
        .run(tauri::generate_context!())
        .expect("error while running BibTrace desktop application");
}
