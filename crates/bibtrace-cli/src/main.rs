use anyhow::Result;
use bibtrace_core::{BibTraceEngine, ExportReportRequest, StartRunRequest};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "bibtrace",
    version,
    about = "BibTrace (引溯) — Deterministic LaTeX .bib Verification & Provenance CLI"
)]
struct Cli {
    /// Optional override for local SQLite data & index directory (or set BIBTRACE_DATA_DIR)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Import and verify a .bib file directly from the terminal, optionally exporting PDF/HTML/JSON reports
    Check {
        /// Path to input .bib file
        bib_path: PathBuf,
        /// Run strictly offline using only parsing, local dedup, and ACL local index
        #[arg(long)]
        local_only: bool,
        /// Comma-separated list of enabled sources (defaults to recommended sources)
        #[arg(long)]
        sources: Option<String>,
        /// Optional comma-separated list of required fields (e.g. title,author,year,venue,doi)
        #[arg(long)]
        required_fields: Option<String>,
        /// Enable opt-in Round 2 LLM edge-case assist (uses configured OpenAI-compatible settings)
        #[arg(long)]
        llm_assist: bool,
        /// Report language: zh-CN or en-US
        #[arg(long, default_value = "zh-CN")]
        lang: String,
        /// Output PDF report path
        #[arg(long)]
        pdf: Option<PathBuf>,
        /// Output standalone HTML report path
        #[arg(long)]
        html: Option<PathBuf>,
        /// Output JSON snapshot path
        #[arg(long)]
        json: Option<PathBuf>,
    },
    /// Rebuild or sync the local read-only ACL Anthology SQLite index
    IndexSync {
        /// Optional local .bib or .bib.gz file (downloads official anthology.bib.gz if omitted)
        #[arg(long)]
        from_file: Option<PathBuf>,
    },
    /// List verification run history stored in local SQLite database
    Runs,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let engine = match &cli.data_dir {
        Some(dir) => {
            std::fs::create_dir_all(dir.join("indices"))?;
            BibTraceEngine::with_paths(
                &dir.join("bibtrace.sqlite3"),
                &dir.join("indices").join("acl_anthology.sqlite3"),
            )?
        }
        None => BibTraceEngine::open_default()?,
    };

    match cli.command {
        Commands::Check {
            bib_path,
            local_only,
            sources,
            required_fields,
            llm_assist,
            lang,
            pdf,
            html,
            json,
        } => {
            let ov = engine.import_bib_file(&bib_path, None, &lang)?;
            println!(
                "[BibTrace] Imported {} — total: {}, papers: {}, other: {}, parse_errors: {}, dup_keys: {}",
                ov.file_name,
                ov.counts.total,
                ov.counts.paper_count,
                ov.counts.other_resource_count,
                ov.counts.parse_error_count,
                ov.counts.duplicate_key_count
            );

            let requested_sources: Vec<String> = match sources {
                Some(s) => s
                    .split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect(),
                None => engine
                    .get_providers()?
                    .into_iter()
                    .filter(|p| p.user_enabled)
                    .map(|p| p.provider)
                    .collect(),
            };

            let policy = if local_only {
                "local_only".to_string()
            } else {
                "recommended".to_string()
            };

            let parsed_req_fields = required_fields.map(|rf| {
                rf.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            });

            let final_ov = engine
                .execute_run(StartRunRequest {
                    run_id: ov.run_id.clone(),
                    requested_sources,
                    fallback_policy: policy,
                    use_historical_cache: true,
                    concurrency: Some(4),
                    required_fields: parsed_req_fields,
                    enable_llm_assist: llm_assist,
                })
                .await?;

            println!(
                "[BibTrace] Completed run {} (revision r{}): {:?}",
                final_ov.run_id, final_ov.revision, final_ov.counts.primary_status_counts
            );

            for (fmt, path_opt) in [("PDF", pdf), ("HTML", html), ("JSON", json)] {
                if let Some(target_path) = path_opt {
                    engine.export_report(&ExportReportRequest {
                        run_id: final_ov.run_id.clone(),
                        revision: Some(final_ov.revision),
                        format: fmt.to_string(),
                        target_path: target_path.clone(),
                        filter_entry_ids: None,
                        filter_description: None,
                        language: Some(lang.clone()),
                    })?;
                    println!("[BibTrace] Exported {} report -> {}", fmt, target_path.display());
                }
            }
        }
        Commands::IndexSync { from_file } => {
            let custom_bytes = match from_file {
                Some(p) => Some(std::fs::read(p)?),
                None => None,
            };
            let meta = engine.refresh_acl_index(custom_bytes.as_deref()).await?;
            println!(
                "[BibTrace] ACL index ready: version={}, entries={}, sha256={}",
                meta.version, meta.entry_count, meta.sha256
            );
        }
        Commands::Runs => {
            let runs = engine.storage.list_runs(false)?;
            for r in runs {
                println!(
                    "{} | {} | status={} | r{} | total={} | created={}",
                    r.run_id, r.file_name, r.status, r.revision, r.counts.total, r.created_at
                );
            }
        }
    }

    Ok(())
}
