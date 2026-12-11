//! Structured verification report (Markdown + JSON) separating deterministic
//! census checks from statistical primary-source PDF audits.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::domain::{
    gates::{GateOutcome, GateReport},
    parity::Finding,
    stats::{StratifiedEstimate, StratumAuditResult},
};

/// Complete verification report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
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
        let _ = writeln!(
            out,
            "- **Sections scanned:** {} across {} terms",
            self.total_sections_scanned, self.distinct_terms
        );
        let _ = writeln!(out, "- **Sampling seed:** `{}`", self.seed);
        let _ = writeln!(
            out,
            "- **Stage 1 CSV gates:** {}",
            if self.csv_gates.iter().all(GateReport::passed) {
                "ALL PASSED"
            } else {
                "FAILED"
            }
        );
        if !self.sqlite_census_gates.is_empty() {
            let _ = writeln!(
                out,
                "- **Stage 2 SQLite 100% census:** {}",
                if self.sqlite_census_gates.iter().all(GateReport::passed) {
                    "ALL PASSED"
                } else {
                    "FAILED"
                }
            );
        }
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
        } else {
            let _ = writeln!(
                out,
                "- **Primary-source PDF audit:** not run (visual dual-coder disabled)"
            );
        }

        render_gate_table(
            &mut out,
            "Stage 1: Extractor CSV Gates (100% of Sections)",
            &self.csv_gates,
        );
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
