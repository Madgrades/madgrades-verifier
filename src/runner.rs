//! Application runner orchestrating the 4-stage zero-circularity verifier:
//! - Stage 1: Extractor CSV gates (100% of sections) + optional MECE stratified
//!   blind visual PDF dual-coder audit.
//! - Stage 2: 100% exact CSV -> `course-db.sqlite` census via `sqlx`.
//! - Stage 3+4: Surgical live HTML canary checks (`.numeral.big`, MathML within
//!   `0.0055`, exact `#page=<N>` PDF citation, and redacted/no-GPA checks).

use std::{collections::BTreeSet, path::Path, time::Duration};

use reqwest::header::{COOKIE, HeaderMap, HeaderValue};
use thiserror::Error;

use crate::{
    domain::{
        config::{AuditConfig, VisualDualCoderConfig},
        gates::{GateOutcome, GateReport, evaluate_gates},
        parity::{
            Finding, PipelineStage, check_entity_canary, check_site_canary, check_visual_agreement,
        },
        report::{AuditReport, Stage, StageResult, StageStatus},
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
    #[error("--site-cookie isn't a valid header value: {0}")]
    Cookie(#[from] reqwest::header::InvalidHeaderValue),
}

/// Whether to run the primary-source PDF visual audit.
pub enum VisualAudit<'a> {
    /// Read the sampled sections with this coder.
    Run(&'a dyn VisualDualCoder),
    /// Don't, for this reason, which the report shows.
    Skipped(String),
}

/// Optional verification parameters passed from the CLI.
pub struct RunOptions<'a> {
    /// `madgrades-course-data/clean/grades`, for the CSV gates, the census and
    /// the PDF audits. Without it they're skipped.
    pub grades_dir: Option<&'a Path>,
    pub sqlite_db: Option<&'a Path>,
    pub pdf_dir: Option<&'a Path>,
    pub site_url: Option<&'a str>,
    /// A `Cookie` header the canaries send, such as the one that keeps the
    /// beta from sending a request to production.
    pub site_cookie: Option<&'a str>,
    pub canary_count: usize,
    /// Optional single-semester target for new-semester PDF extraction audits (`n = 60`).
    pub target_term: Option<u16>,
    pub visual: VisualAudit<'a>,
}

fn skipped(stage: Stage, reason: &str) -> StageResult {
    StageResult {
        stage,
        status: StageStatus::Skipped {
            reason: reason.to_owned(),
        },
    }
}

/// How a stage of gates went: failed if any gate failed or none checked
/// anything, since a gate skipped for want of a baseline checked nothing.
fn from_gates(stage: Stage, gates: &[GateReport]) -> StageResult {
    let names = |keep: fn(&GateOutcome) -> bool| -> Vec<&str> {
        gates
            .iter()
            .filter(|g| keep(&g.outcome))
            .map(|g| g.name.as_str())
            .collect()
    };
    let failed = names(|o| matches!(o, GateOutcome::Failed { .. }));
    let skipped = names(|o| matches!(o, GateOutcome::SkippedNoBaseline { .. }));
    let status = if !failed.is_empty() {
        StageStatus::Failed {
            reason: format!("failed: {}", failed.join(", ")),
        }
    } else if skipped.len() == gates.len() {
        StageStatus::Failed {
            reason: "checked nothing".to_owned(),
        }
    } else {
        StageStatus::Passed
    };
    StageResult { stage, status }
}

/// Runs the 4-stage verification suite and returns a structured `AuditReport`.
/// A stage it can't run for lack of an input is skipped, and one that ran but
/// checked nothing fails.
pub async fn run_audit(
    config: &AuditConfig,
    opts: &RunOptions<'_>,
) -> Result<AuditReport, RunnerError> {
    let records = match opts.grades_dir {
        Some(dir) => load_grades_dir(dir)?,
        None => Vec::new(),
    };
    let distinct_terms = records
        .iter()
        .map(|r| r.term_code)
        .collect::<BTreeSet<_>>()
        .len();
    let mut stages = Vec::new();

    // Stage 1: 100% corpus CSV gates (per-term across all terms) + optional
    // last-page Registrar PDF Grand Total checksum.
    let mut csv_gates = Vec::new();
    if opts.grades_dir.is_some() {
        csv_gates = evaluate_gates(&config.release_gates, &records);
        stages.push(if records.is_empty() {
            StageResult {
                stage: Stage::CsvGates,
                status: StageStatus::Failed {
                    reason: "--grades-dir has no sections".to_owned(),
                },
            }
        } else {
            from_gates(Stage::CsvGates, &csv_gates)
        });
    } else {
        stages.push(skipped(Stage::CsvGates, "no --grades-dir"));
    }
    match (opts.grades_dir, opts.pdf_dir) {
        (Some(_), Some(pdf_dir)) => {
            // Asked for and matching no PDF, it checked nothing, which fails.
            let total = check_pdf_grand_totals(pdf_dir, &records);
            stages.push(from_gates(
                Stage::PdfGrandTotal,
                std::slice::from_ref(&total),
            ));
            csv_gates.push(total);
        }
        (None, _) => stages.push(skipped(Stage::PdfGrandTotal, "no --grades-dir")),
        (Some(_), None) => stages.push(skipped(Stage::PdfGrandTotal, "no --pdf-dir")),
    }

    // Stage 2: 100% exact CSV -> course-db.sqlite census.
    let sqlite_census_gates = match (opts.grades_dir, opts.sqlite_db) {
        (Some(_), Some(db_path)) => {
            let gates = run_sqlite_census(db_path, &records).await?;
            stages.push(from_gates(Stage::SqliteCensus, &gates));
            gates
        }
        (None, _) => {
            stages.push(skipped(Stage::SqliteCensus, "no --grades-dir"));
            Vec::new()
        }
        (Some(_), None) => {
            stages.push(skipped(Stage::SqliteCensus, "no --sqlite-db"));
            Vec::new()
        }
    };

    // Stage 3+4: Surgical live site HTML canary checks backed by course-db.sqlite.
    let (stage, site_canary_findings) = canary_stage(opts).await?;
    stages.push(stage);

    // Stage 1B: Primary-source PDF MECE stratified visual dual-coder audit.
    let (stage, visual_strata, visual_findings) = visual_stage(config, &records, opts).await;
    stages.push(stage);

    let visual_stratified_estimate = StratifiedEstimate::compute(&visual_strata);

    let mut report = AuditReport {
        stages,
        required: Vec::new(),
        passed: false,
        seed: config.seed,
        total_sections_scanned: records.len(),
        distinct_terms,
        csv_gates,
        sqlite_census_gates,
        site_canary_findings,
        visual_strata,
        visual_stratified_estimate,
        visual_findings,
    };
    report.require(&[]);
    Ok(report)
}

/// Runs the live site canaries if it can, with how they went.
async fn canary_stage(opts: &RunOptions<'_>) -> Result<(StageResult, Vec<Finding>), RunnerError> {
    let (Some(db_path), Some(site_url)) = (opts.sqlite_db, opts.site_url) else {
        let reason = if opts.sqlite_db.is_none() {
            "no --sqlite-db"
        } else {
            "no --site-url"
        };
        return Ok((skipped(Stage::SiteCanaries, reason), Vec::new()));
    };
    if opts.canary_count == 0 {
        return Ok((
            skipped(Stage::SiteCanaries, "--canary-count is 0"),
            Vec::new(),
        ));
    }
    let (findings, courses, entities) =
        run_site_canaries(db_path, site_url, opts.site_cookie, opts.canary_count).await?;
    let mismatches = findings
        .iter()
        .filter(|f| matches!(f, Finding::DeterministicMismatch { .. }))
        .count();
    let status = if courses == 0 || entities == 0 {
        StageStatus::Failed {
            reason: format!("selected {courses} course and {entities} other pages; needs both"),
        }
    } else if mismatches > 0 {
        StageStatus::Failed {
            reason: format!("{mismatches} of {} pages disagree", findings.len()),
        }
    } else {
        StageStatus::Passed
    };
    let stage = StageResult {
        stage: Stage::SiteCanaries,
        status,
    };
    Ok((stage, findings))
}

/// Runs the PDF visual audit if it can, with how it went.
async fn visual_stage(
    config: &AuditConfig,
    records: &[crate::domain::types::SectionRecord],
    opts: &RunOptions<'_>,
) -> (StageResult, Vec<StratumAuditResult>, Vec<Finding>) {
    let coder = match (&opts.visual, opts.grades_dir) {
        (VisualAudit::Skipped(reason), _) => {
            return (
                skipped(Stage::PdfVisualAudit, reason),
                Vec::new(),
                Vec::new(),
            );
        }
        (VisualAudit::Run(_), None) => {
            return (
                skipped(Stage::PdfVisualAudit, "no --grades-dir"),
                Vec::new(),
                Vec::new(),
            );
        }
        (VisualAudit::Run(coder), Some(_)) => *coder,
    };
    let (strata, findings) = run_visual_audit(config, records, opts.target_term, coder).await;
    let flagged = findings
        .iter()
        .filter(|f| {
            matches!(
                f,
                Finding::VisualDisagreement { .. } | Finding::NeedsHumanReview { .. }
            )
        })
        .count();
    let status = if strata.iter().all(|s| s.sampled_size == 0) {
        StageStatus::Failed {
            reason: "read no sections".to_owned(),
        }
    } else if flagged > 0 {
        StageStatus::Failed {
            reason: format!("{flagged} sections disagree or need review"),
        }
    } else {
        StageStatus::Passed
    };
    let stage = StageResult {
        stage: Stage::PdfVisualAudit,
        status,
    };
    (stage, strata, findings)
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
    site_cookie: Option<&str>,
    canary_count: usize,
) -> Result<(Vec<Finding>, usize, usize), RunnerError> {
    let canaries = select_site_canaries(db_path, canary_count).await?;
    let mut headers = HeaderMap::new();
    if let Some(cookie) = site_cookie {
        let mut value = HeaderValue::from_str(cookie)?;
        value.set_sensitive(true);
        headers.insert(COOKIE, value);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("madgrades-verifier/0.1")
        .default_headers(headers)
        .build()?;
    let tol = Tolerance::DEFAULT_DISPLAY_GPA;
    let courses = canaries.len();
    let mut findings = Vec::with_capacity(courses);
    for canary in canaries {
        match fetch_course_canary(
            &client,
            site_url,
            &canary.course_code,
            canary.expected.term_code,
        )
        .await
        {
            Ok(obs) if !same_origin(&obs.url, site_url) => {
                findings.push(left_the_site(
                    canary.expected.label,
                    canary.expected.term_code,
                    &obs.url,
                ));
            }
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
    let entities = select_entity_canaries(db_path, (canary_count / 4).max(1)).await?;
    let entity_count = entities.len();
    for expected in entities {
        match fetch_entity_canary(&client, site_url, &expected.path).await {
            Ok(obs) if !same_origin(&obs.url, site_url) => {
                findings.push(left_the_site(expected.label, expected.term_code, &obs.url));
            }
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
    Ok((findings, courses, entity_count))
}

/// Whether `url` is on the site at `site_url`. A canary that was redirected
/// elsewhere, such as from the beta to production, read another site.
fn same_origin(url: &str, site_url: &str) -> bool {
    match (reqwest::Url::parse(url), reqwest::Url::parse(site_url)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

fn left_the_site(label: String, term_code: u16, url: &str) -> Finding {
    Finding::DeterministicMismatch {
        subject_and_number: label,
        term_code,
        stage: PipelineStage::SqliteToSiteHtml,
        field: "final_url".to_owned(),
        expected: "a page on --site-url".to_owned(),
        actual: url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    #[gtest]
    fn tells_a_page_redirected_off_the_site() {
        expect_that!(
            same_origin(
                "https://beta.madgrades.com/courses/a?x=1",
                "https://beta.madgrades.com"
            ),
            eq(true)
        );
        expect_that!(
            same_origin(
                "https://madgrades.com/courses/a",
                "https://beta.madgrades.com"
            ),
            eq(false)
        );
        expect_that!(
            same_origin("http://127.0.0.1:8081/a", "http://127.0.0.1:8080"),
            eq(false)
        );
    }

    #[gtest]
    fn gates_that_all_lacked_a_baseline_checked_nothing() {
        let skipped = GateReport {
            name: "fall_volume_drift".to_owned(),
            outcome: GateOutcome::SkippedNoBaseline {
                reason: "no prior terms".to_owned(),
            },
        };
        expect_that!(
            from_gates(Stage::CsvGates, std::slice::from_ref(&skipped)).status,
            eq(&StageStatus::Failed {
                reason: "checked nothing".to_owned()
            })
        );
        expect_that!(
            from_gates(Stage::CsvGates, &[]).status,
            eq(&StageStatus::Failed {
                reason: "checked nothing".to_owned()
            })
        );
    }
}
