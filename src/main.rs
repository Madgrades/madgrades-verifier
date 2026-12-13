use std::{env, fs, path::PathBuf, process::ExitCode};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use madgrades_verifier::{
    domain::config::{VisualDualCoderConfig, parse_textproto},
    domain::report::Stage,
    runner::{RunOptions, VisualAudit, run_audit},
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
        /// Path to `madgrades-course-data/clean/grades`. Without it, the
        /// CSV gates, the census and the PDF audits are skipped, as for a
        /// canary run against a live site.
        #[arg(long)]
        grades_dir: Option<PathBuf>,
        /// Optional path to `course-db.sqlite` for Stage 2 100% exact census + canary expectations.
        #[arg(long)]
        sqlite_db: Option<PathBuf>,
        /// Optional path to Registrar PDF archive for blind visual dual-coding.
        #[arg(long)]
        pdf_dir: Option<PathBuf>,
        /// Optional live site base URL (e.g. http://127.0.0.1:8080 or https://staging.madgrades.com).
        #[arg(long, requires = "sqlite_db")]
        site_url: Option<String>,
        /// A `Cookie` header for the canaries' requests, such as
        /// `madgrades_check=release-canary`, which keeps the beta serving them.
        #[arg(long)]
        site_cookie: Option<String>,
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
        /// A stage that must pass; any other status for it fails the run.
        /// Repeat for each, such as `--require sqlite_census`.
        #[arg(long = "require", value_enum)]
        required: Vec<Stage>,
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
            site_cookie,
            canary_count,
            target_term,
            out_md,
            out_json,
            required,
        } => {
            let raw = fs::read_to_string(&config)
                .with_context(|| format!("reading config {}", config.display()))?;
            let cfg = parse_textproto(&raw).context("parsing verify.textproto")?;

            // A disabled audit is skipped and the report says so. An enabled one
            // that can't run fails the run rather than passing without it.
            let visual_box: Option<Box<dyn VisualDualCoder>> = match &cfg.visual_dual_coder {
                _ if grades_dir.is_none() => None,
                VisualDualCoderConfig::Disabled => None,
                VisualDualCoderConfig::Enabled {
                    provider,
                    model,
                    max_pages,
                    ..
                } => {
                    if provider != "gemini" {
                        bail!("visual_dual_coder's provider {provider:?} isn't supported");
                    }
                    let Some(dir) = pdf_dir.as_ref() else {
                        bail!("visual_dual_coder is enabled, but --pdf-dir isn't set");
                    };
                    let api_key = env::var("GEMINI_API_KEY").unwrap_or_default();
                    if api_key.is_empty() {
                        bail!("visual_dual_coder is enabled, but GEMINI_API_KEY isn't set");
                    }
                    Some(Box::new(GeminiVisualDualCoder::new(
                        api_key,
                        model.clone(),
                        dir.clone(),
                        max_pages.get(),
                    )?))
                }
            };
            let visual = match visual_box.as_deref() {
                Some(coder) => VisualAudit::Run(coder),
                None if grades_dir.is_none() => VisualAudit::Skipped("no --grades-dir".to_owned()),
                None => VisualAudit::Skipped("disabled in verify.textproto".to_owned()),
            };

            let mut report = run_audit(
                &cfg,
                &RunOptions {
                    grades_dir: grades_dir.as_deref(),
                    sqlite_db: sqlite_db.as_deref(),
                    pdf_dir: pdf_dir.as_deref(),
                    site_url: site_url.as_deref(),
                    site_cookie: site_cookie.as_deref(),
                    canary_count,
                    target_term,
                    visual,
                },
            )
            .await?;
            report.require(&required);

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

            if report.passed {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
    }
}
