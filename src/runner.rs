//! Application runner orchestrating the 4-stage zero-circularity verifier:
//! - Stage 1: Extractor CSV gates (100% of sections) + optional MECE stratified
//!   blind visual PDF dual-coder audit.
//! - Stage 2: 100% exact CSV -> `course-db.sqlite` census via `sqlx`.
//! - Stage 3+4: Surgical live HTML canary checks (`.numeral.big`, MathML within
//!   `0.0055`, exact `#page=<N>` PDF citation, and redacted/no-GPA checks).

use std::{collections::BTreeSet, path::Path, time::Duration};

use thiserror::Error;

use crate::{
    domain::{
        config::{AuditConfig, VisualDualCoderConfig},
        gates::evaluate_gates,
        parity::{
            Finding, PipelineStage, check_entity_canary, check_site_canary, check_visual_agreement,
        },
        report::AuditReport,
        sampler::draw_stratified_samples,
        stats::{StratifiedEstimate, StratumAuditResult, WilsonInterval},
        types::{SectionReporting, Tolerance},
    },
    sources::{
        csv_grades::{CsvSourceError, load_grades_dir},
        pdf_grand_total::check_pdf_grand_totals,
        site_html::{fetch_course_canary, fetch_entity_canary},
        sqlite_census::{
            SqliteCensusError, run_sqlite_census, select_entity_canaries, select_site_canaries,
        },
        visual::VisualDualCoder,
    },
};

#[derive(Debug, Error)]
pub enum RunnerError {
    #[error(transparent)]
    Csv(#[from] CsvSourceError),
    #[error(transparent)]
    Sqlite(#[from] SqliteCensusError),
    #[error("failed to build HTTP client: {0}")]
    HttpClient(#[from] reqwest::Error),
}

/// Optional verification parameters passed from the CLI.
pub struct RunOptions<'a> {
    pub grades_dir: &'a Path,
    pub sqlite_db: Option<&'a Path>,
    pub pdf_dir: Option<&'a Path>,
    pub site_url: Option<&'a str>,
    pub canary_count: usize,
    /// Optional single-semester target for new-semester PDF extraction audits (`n = 60`).
    pub target_term: Option<u16>,
    pub visual_coder: Option<&'a dyn VisualDualCoder>,
}

/// Runs the 4-stage verification suite and returns a structured `AuditReport`.
pub async fn run_audit(
    config: &AuditConfig,
    opts: &RunOptions<'_>,
) -> Result<AuditReport, RunnerError> {
    let records = load_grades_dir(opts.grades_dir)?;
    let distinct_terms = records
        .iter()
        .map(|r| r.term_code)
        .collect::<BTreeSet<_>>()
        .len();

    // Stage 1: 100% corpus CSV gates (per-term across all terms) + optional
    // last-page Registrar PDF Grand Total checksum.
    let mut csv_gates = evaluate_gates(&config.release_gates, &records);
    if let Some(pdf_dir) = opts.pdf_dir {
        csv_gates.push(check_pdf_grand_totals(pdf_dir, &records));
    }

    // Stage 2: 100% exact CSV -> course-db.sqlite census.
    let sqlite_census_gates = match opts.sqlite_db {
        Some(db_path) => run_sqlite_census(db_path, &records).await?,
        None => Vec::new(),
    };

    // Stage 3+4: Surgical live site HTML canary checks backed by course-db.sqlite.
    let site_canary_findings = match (opts.sqlite_db, opts.site_url) {
        (Some(db_path), Some(site_url)) if opts.canary_count > 0 => {
            run_site_canaries(db_path, site_url, opts.canary_count).await?
        }
        _ => Vec::new(),
    };

    // Stage 1B: Primary-source PDF MECE stratified visual dual-coder audit.
    let (visual_strata, visual_findings) = match opts.visual_coder {
        Some(coder) => run_visual_audit(config, &records, opts.target_term, coder).await,
        None => (Vec::new(), Vec::new()),
    };

    let visual_stratified_estimate = StratifiedEstimate::compute(&visual_strata);

    Ok(AuditReport {
        seed: config.seed,
        total_sections_scanned: records.len(),
        distinct_terms,
        csv_gates,
        sqlite_census_gates,
        site_canary_findings,
        visual_strata,
        visual_stratified_estimate,
        visual_findings,
    })
}

async fn run_visual_audit(
    config: &AuditConfig,
    records: &[crate::domain::types::SectionRecord],
    target_term: Option<u16>,
    coder: &dyn VisualDualCoder,
) -> (Vec<StratumAuditResult>, Vec<Finding>) {
    let visual_tol = match &config.visual_dual_coder {
        VisualDualCoderConfig::Enabled { gpa_tolerance, .. } => *gpa_tolerance,
        VisualDualCoderConfig::Disabled => Tolerance::DEFAULT_DISPLAY_GPA,
    };
    let auditable: Vec<_> = records
        .iter()
        .filter(|rec| {
            if let Some(target) = target_term
                && rec.term_code.raw() != target
            {
                return false;
            }
            matches!(
                (rec.pdf_page, rec.reporting),
                (Some(_), SectionReporting::Reported { letters, .. })
                    if letters.weighted_gpa().is_some()
            )
        })
        .cloned()
        .collect();
    let samples = draw_stratified_samples(config.seed, &config.strata, &auditable);
    let mut visual_strata = Vec::new();
    let mut visual_findings = Vec::new();
    for stratum in &samples {
        if stratum.population_size == 0 {
            continue;
        }
        let mut audited = 0_u64;
        let mut exact = 0_u64;
        let mut needs_review = 0_u64;
        for rec in &stratum.sampled {
            if let (Some(page), SectionReporting::Reported { letters, .. }) =
                (rec.pdf_page, rec.reporting)
                && let Some(gpa) = letters.weighted_gpa()
            {
                let label = format!("{} {}", rec.subject_abbreviation, rec.course_number);
                if let Some(outcome) = coder
                    .read_section(rec.term_code, page, &label, &rec.section)
                    .await
                {
                    audited += 1;
                    let finding = check_visual_agreement(
                        &label,
                        rec.term_code.raw(),
                        gpa,
                        rec.num_grades,
                        &outcome,
                        visual_tol,
                    );
                    match &finding {
                        Finding::ExactMatch { .. } => exact += 1,
                        Finding::NeedsHumanReview { .. } => needs_review += 1,
                        _ => {}
                    }
                    visual_findings.push(finding);
                }
            }
        }
        visual_strata.push(StratumAuditResult {
            name: stratum.stratum_name.clone(),
            population_size: stratum.population_size as u64,
            sampled_size: audited,
            exact_matches: exact,
            needs_human_review: needs_review,
            wilson_95: WilsonInterval::compute(exact, audited),
        });
    }
    (visual_strata, visual_findings)
}

async fn run_site_canaries(
    db_path: &Path,
    site_url: &str,
    canary_count: usize,
) -> Result<Vec<Finding>, RunnerError> {
    let canaries = select_site_canaries(db_path, canary_count).await?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("madgrades-verifier/0.1")
        .build()?;
    let tol = Tolerance::DEFAULT_DISPLAY_GPA;
    let mut findings = Vec::with_capacity(canaries.len());
    for canary in canaries {
        match fetch_course_canary(
            &client,
            site_url,
            &canary.course_code,
            canary.expected.term_code,
        )
        .await
        {
            Ok(obs) => findings.push(check_site_canary(&canary.expected, &obs, tol)),
            Err(err) => findings.push(Finding::DeterministicMismatch {
                subject_and_number: canary.expected.label,
                term_code: canary.expected.term_code,
                stage: PipelineStage::SqliteToSiteHtml,
                field: "http_fetch".to_owned(),
                expected: "HTTP 200".to_owned(),
                actual: err.to_string(),
            }),
        }
    }
    // Instructor, subject and semester pages cite their headline GPA too.
    for expected in select_entity_canaries(db_path, (canary_count / 4).max(1)).await? {
        match fetch_entity_canary(&client, site_url, &expected.path).await {
            Ok(obs) => findings.push(check_entity_canary(&expected, &obs, tol)),
            Err(err) => findings.push(Finding::DeterministicMismatch {
                subject_and_number: expected.label,
                term_code: expected.term_code,
                stage: PipelineStage::SqliteToSiteHtml,
                field: "http_fetch".to_owned(),
                expected: "HTTP 200".to_owned(),
                actual: err.to_string(),
            }),
        }
    }
    Ok(findings)
}
