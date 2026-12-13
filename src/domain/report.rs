//! Structured verification report (Markdown + JSON) separating deterministic
//! census checks from statistical primary-source PDF audits.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::domain::{
    gates::{GateOutcome, GateReport},
    parity::Finding,
    stats::{StratifiedEstimate, StratumAuditResult},
};

/// A stage of the verifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Stage 1: the extractor CSV gates.
    CsvGates,
    /// Stage 1: each term's Registrar PDF Grand Total against its rows.
    PdfGrandTotal,
    /// Stage 2: the CSV to `course-db.sqlite` census.
    SqliteCensus,
    /// Stages 3 and 4: the live site canaries.
    SiteCanaries,
    /// Stage 1B: the primary-source PDF visual dual-coder audit.
    PdfVisualAudit,
}

impl Stage {
    pub const fn name(self) -> &'static str {
        match self {
            Self::CsvGates => "csv_gates",
            Self::PdfGrandTotal => "pdf_grand_total",
            Self::SqliteCensus => "sqlite_census",
            Self::SiteCanaries => "site_canaries",
            Self::PdfVisualAudit => "pdf_visual_audit",
        }
    }
}

/// How a stage went. A skipped stage checked nothing, so it never counts as
/// passed: the report lists it apart, with why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StageStatus {
    Passed,
    Failed { reason: String },
    Skipped { reason: String },
}

/// A stage and how it went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageResult {
    pub stage: Stage,
    #[serde(flatten)]
    pub status: StageStatus,
}

/// Complete verification report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    /// Every stage, in order, whether it ran or not.
    pub stages: Vec<StageResult>,
    /// The stages the caller required to pass (`--require`). Any other
    /// status for one of them fails the run.
    pub required: Vec<Stage>,
    /// The verdict: [`Self::passed`], kept in the JSON so readers needn't
    /// recompute it.
    pub passed: bool,
    pub seed: u64,
    pub total_sections_scanned: usize,
    pub distinct_terms: usize,
    /// Stage 1: Extractor CSV gates (100% of sections).
    pub csv_gates: Vec<GateReport>,
    /// Stage 2: Exact CSV -> `course-db.sqlite` census gates (100% of rows/MVs).
    pub sqlite_census_gates: Vec<GateReport>,
    /// Stage 3+4: Surgical live site HTML canary checks (not a statistical sample).
    pub site_canary_findings: Vec<Finding>,
    /// Stage 1B: Primary-source PDF visual dual-coder MECE stratified audit.
    pub visual_strata: Vec<StratumAuditResult>,
    pub visual_stratified_estimate: Option<StratifiedEstimate>,
    pub visual_findings: Vec<Finding>,
}

impl AuditReport {
    /// Whether no stage failed, at least one passed, and every required
    /// stage passed. Skipped stages don't fail the run on their own, and
    /// aren't passes either: [`Self::skipped`] lists them.
    pub fn passed(&self) -> bool {
        let failed = self
            .stages
            .iter()
            .any(|s| matches!(s.status, StageStatus::Failed { .. }));
        let any_passed = self.passed_stages().next().is_some();
        let required_passed = self
            .required
            .iter()
            .all(|r| self.passed_stages().any(|p| p == *r));
        !failed && any_passed && required_passed
    }

    /// Requires `stages` to pass, and records the verdict.
    pub fn require(&mut self, stages: &[Stage]) {
        self.required = stages.to_vec();
        self.passed = self.passed();
    }

    /// The stages that passed.
    pub fn passed_stages(&self) -> impl Iterator<Item = Stage> + '_ {
        self.stages
            .iter()
            .filter(|s| s.status == StageStatus::Passed)
            .map(|s| s.stage)
    }

    /// The stages that didn't run, with why.
    pub fn skipped(&self) -> impl Iterator<Item = (Stage, &str)> + '_ {
        self.stages.iter().filter_map(|s| match &s.status {
            StageStatus::Skipped { reason } => Some((s.stage, reason.as_str())),
            _ => None,
        })
    }

    pub fn all_gates_passed(&self) -> bool {
        self.csv_gates.iter().all(GateReport::passed)
            && self.sqlite_census_gates.iter().all(GateReport::passed)
    }

    pub fn has_deterministic_mismatches(&self) -> bool {
        self.site_canary_findings
            .iter()
            .any(|f| matches!(f, Finding::DeterministicMismatch { .. }))
    }

    pub fn has_visual_flags(&self) -> bool {
        self.visual_findings.iter().any(|f| {
            matches!(
                f,
                Finding::VisualDisagreement { .. } | Finding::NeedsHumanReview { .. }
            )
        })
    }

    /// Renders an honest, publication-ready Markdown verification report.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Madgrades Verification Report\n");
        render_verdict(&mut out, self);
        if self.total_sections_scanned > 0 {
            let _ = writeln!(
                out,
                "- **Sections scanned:** {} across {} terms",
                self.total_sections_scanned, self.distinct_terms
            );
        }
        let _ = writeln!(out, "- **Sampling seed:** `{}`", self.seed);
        if !self.site_canary_findings.is_empty() {
            let exact = self
                .site_canary_findings
                .iter()
                .filter(|f| f.is_exact_match())
                .count();
            let _ = writeln!(
                out,
                "- **Stage 3+4 live canary checks:** {exact}/{} exact (hero GPA + MathML + exact `#page=N`)",
                self.site_canary_findings.len()
            );
        }
        if let Some(est) = self.visual_stratified_estimate {
            let _ = writeln!(
                out,
                "- **Primary-source PDF stratified audit:** {:.2}% (95% LCB: {:.2}%, n={} across MECE strata)",
                est.weighted_point_estimate * 100.0,
                est.lower_95 * 100.0,
                est.total_sampled
            );
        }

        if !self.csv_gates.is_empty() {
            render_gate_table(
                &mut out,
                "Stage 1: Extractor CSV Gates (100% of Sections)",
                &self.csv_gates,
            );
        }
        if !self.sqlite_census_gates.is_empty() {
            render_gate_table(
                &mut out,
                "Stage 2: CSV to `course-db.sqlite` Exact Census (100% Coverage)",
                &self.sqlite_census_gates,
            );
        }

        if !self.visual_strata.is_empty() {
            let _ = writeln!(
                out,
                "\n## Primary-Source PDF Audit (MECE Era Strata)\n\n| Stratum | Population | Sampled | Exact | Needs Review | 95% Wilson CI |\n| --- | ---: | ---: | ---: | ---: | --- |"
            );
            for s in &self.visual_strata {
                let ci = match s.wilson_95 {
                    Some(w) => format!("{:.2}% to {:.2}%", w.lower_95 * 100.0, w.upper_95 * 100.0),
                    None => "n/a".to_owned(),
                };
                let _ = writeln!(
                    out,
                    "| `{}` | {} | {} | {} | {} | {ci} |",
                    s.name,
                    s.population_size,
                    s.sampled_size,
                    s.exact_matches,
                    s.needs_human_review
                );
            }
        }

        let all_issues: Vec<&Finding> = self
            .site_canary_findings
            .iter()
            .chain(self.visual_findings.iter())
            .filter(|f| !f.is_exact_match())
            .collect();
        render_issues(&mut out, &all_issues);

        out
    }
}

fn render_verdict(out: &mut String, report: &AuditReport) {
    let passed: Vec<&str> = report.passed_stages().map(Stage::name).collect();
    let skipped: Vec<String> = report
        .skipped()
        .map(|(stage, reason)| format!("`{}` ({reason})", stage.name()))
        .collect();
    let required: Vec<&str> = report.required.iter().map(|s| s.name()).collect();
    if !required.is_empty() {
        let _ = writeln!(out, "Required to pass: {}.\n", required.join(", "));
    }
    let _ = writeln!(
        out,
        "**Verdict: {}.** Passed: {}. Skipped, so not counted as passed: {}.\n",
        if report.passed { "PASS" } else { "FAIL" },
        if passed.is_empty() {
            "none".to_owned()
        } else {
            passed.join(", ")
        },
        if skipped.is_empty() {
            "none".to_owned()
        } else {
            skipped.join("; ")
        },
    );
    let _ = writeln!(out, "| Stage | Status | Why |\n| --- | --- | --- |");
    for s in &report.stages {
        let (status, why) = match &s.status {
            StageStatus::Passed => ("PASS", ""),
            StageStatus::Failed { reason } => ("FAIL", reason.as_str()),
            StageStatus::Skipped { reason } => ("SKIPPED", reason.as_str()),
        };
        let _ = writeln!(out, "| `{}` | {status} | {why} |", s.stage.name());
    }
    let _ = writeln!(out);
}

fn render_issues(out: &mut String, issues: &[&Finding]) {
    if issues.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n## Discrepancies & Items Requiring Human Review\n");
    for finding in issues {
        match finding {
            Finding::ExactMatch { .. } => {}
            Finding::DeterministicMismatch {
                subject_and_number,
                term_code,
                stage,
                field,
                expected,
                actual,
            } => {
                let _ = writeln!(
                    out,
                    "- **{subject_and_number} ({term_code})** [{stage:?}] `{field}`: expected `{expected}`, got `{actual}`"
                );
            }
            Finding::VisualDisagreement {
                subject_and_number,
                term_code,
                pdf_page,
                extractor_value,
                visual_reader_value,
            } => {
                let _ = writeln!(
                    out,
                    "- **{subject_and_number} ({term_code}, p.{})** [VisualDualCoder]: extractor=`{extractor_value}` vs visual=`{visual_reader_value}`",
                    pdf_page.get()
                );
            }
            Finding::NeedsHumanReview {
                subject_and_number,
                term_code,
                pdf_page,
                reason,
            } => {
                let _ = writeln!(
                    out,
                    "- **{subject_and_number} ({term_code}, p.{})** [NeedsHumanReview]: {reason}",
                    pdf_page.get()
                );
            }
        }
    }
}

fn render_gate_table(out: &mut String, title: &str, gates: &[GateReport]) {
    let _ = writeln!(
        out,
        "\n## {title}\n\n| Gate | Status | Measured | Bound |\n| --- | --- | --- | --- |"
    );
    for gate in gates {
        let (status, measured, bound) = match &gate.outcome {
            GateOutcome::Passed { measured, bound } => ("PASS", measured.as_str(), bound.as_str()),
            GateOutcome::Failed {
                measured, bound, ..
            } => ("FAIL", measured.as_str(), bound.as_str()),
            GateOutcome::SkippedNoBaseline { reason } => ("SKIP", reason.as_str(), "n/a"),
        };
        let _ = writeln!(out, "| `{}` | {status} | {measured} | {bound} |", gate.name);
    }
}
