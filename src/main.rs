use std::{env, fs, path::PathBuf, process::ExitCode};

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use madgrades_verifier::{
    domain::config::{VisualDualCoderConfig, parse_textproto},
    runner::{RunOptions, run_audit},
    sources::visual::{GeminiVisualDualCoder, VisualDualCoder},
};

#[derive(Debug, Parser)]
#[command(
    name = "madgrades-verifier",
    about = "Declarative 4-stage data accuracy verifier for Madgrades."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run Stage 1 CSV gates, Stage 2 SQLite 100% census, and optional live canary / PDF audits.
    Run {
        /// Path to the declarative `verify.textproto` configuration.
        #[arg(long, default_value = "verify.textproto")]
        config: PathBuf,
        /// Path to `madgrades-course-data/clean/grades`.
        #[arg(long)]
        grades_dir: PathBuf,
        /// Optional path to `course-db.sqlite` for Stage 2 100% exact census + canary expectations.
        #[arg(long)]
        sqlite_db: Option<PathBuf>,
        /// Optional path to Registrar PDF archive for blind visual dual-coding.
        #[arg(long)]
        pdf_dir: Option<PathBuf>,
        /// Optional live site base URL (e.g. http://127.0.0.1:8080 or https://staging.madgrades.com).
        #[arg(long)]
        site_url: Option<String>,
        /// Number of diverse SQLite-backed live canary course-terms to verify over HTTP.
        #[arg(long, default_value_t = 16)]
        canary_count: usize,
        /// Optional single term code (e.g. 1264) for dedicated new-semester PDF auditing.
        #[arg(long)]
        target_term: Option<u16>,
        /// Optional path to write the Markdown report.
        #[arg(long)]
        out_md: Option<PathBuf>,
        /// Optional path to write the JSON report.
        #[arg(long)]
        out_json: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run {
            config,
            grades_dir,
            sqlite_db,
            pdf_dir,
            site_url,
            canary_count,
            target_term,
            out_md,
            out_json,
        } => {
            let raw = fs::read_to_string(&config)
                .with_context(|| format!("reading config {}", config.display()))?;
            let cfg = parse_textproto(&raw).context("parsing verify.textproto")?;

            let visual_box: Option<Box<dyn VisualDualCoder>> =
                match (&cfg.visual_dual_coder, pdf_dir.as_ref()) {
                    (
                        VisualDualCoderConfig::Enabled {
                            provider,
                            model,
                            max_pages,
                            ..
                        },
                        Some(dir),
                    ) if provider == "gemini" => {
                        if let Ok(api_key) = env::var("GEMINI_API_KEY")
                            && !api_key.is_empty()
                        {
                            Some(Box::new(GeminiVisualDualCoder::new(
                                api_key,
                                model.clone(),
                                dir.clone(),
                                max_pages.get(),
                            )?))
                        } else {
                            eprintln!("note: GEMINI_API_KEY not set; skipping visual dual-coder");
                            None
                        }
                    }
                    _ => None,
                };

            let report = run_audit(
                &cfg,
                &RunOptions {
                    grades_dir: &grades_dir,
                    sqlite_db: sqlite_db.as_deref(),
                    pdf_dir: pdf_dir.as_deref(),
                    site_url: site_url.as_deref(),
                    canary_count,
                    target_term,
                    visual_coder: visual_box.as_deref(),
                },
            )
            .await?;

            let md = report.to_markdown();
            if let Some(path) = out_md {
                fs::write(&path, &md)
                    .with_context(|| format!("writing markdown report {}", path.display()))?;
            } else {
                eprintln!("{md}");
            }
            if let Some(path) = out_json {
                let json = serde_json::to_string_pretty(&report)?;
                fs::write(&path, json)
                    .with_context(|| format!("writing json report {}", path.display()))?;
            }

            if report.all_gates_passed()
                && !report.has_deterministic_mismatches()
                && !report.has_visual_flags()
            {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
    }
}
