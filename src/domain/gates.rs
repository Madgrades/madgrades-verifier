//! Pure Tier 1 deterministic and statistical release gates.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::domain::{
    config::{ReleaseGateConfig, ReleaseGateRule},
    types::{
        Gpa, LetterCounts, Season, SectionRecord, SectionReporting, Share, TermCode, Tolerance,
    },
};

/// Result of evaluating a single declarative release gate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GateOutcome {
    Passed {
        measured: String,
        bound: String,
    },
    Failed {
        measured: String,
        bound: String,
        examples: Vec<String>,
    },
    SkippedNoBaseline {
        reason: String,
    },
}

/// Named gate paired with its evaluated outcome.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GateReport {
    pub name: String,
    pub outcome: GateOutcome,
}

impl GateReport {
    pub const fn passed(&self) -> bool {
        !matches!(self.outcome, GateOutcome::Failed { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct TermSummary {
    term_code: TermCode,
    total_grades: u64,
    distinct_subjects: usize,
    campus_gpa: Option<Gpa>,
}

fn summarize_terms(records: &[SectionRecord]) -> Vec<TermSummary> {
    struct Acc {
        total_grades: u64,
        subjects: BTreeSet<String>,
        letters: LetterCounts,
    }
    let mut by_term: BTreeMap<TermCode, Acc> = BTreeMap::new();
    for rec in records {
        let entry = by_term.entry(rec.term_code).or_insert_with(|| Acc {
            total_grades: 0,
            subjects: BTreeSet::new(),
            letters: LetterCounts::default(),
        });
        entry.total_grades += u64::from(rec.num_grades);
        entry.subjects.insert(rec.subject_code.clone());
        if let SectionReporting::Reported { letters, .. } = rec.reporting {
            entry.letters.a += letters.a;
            entry.letters.ab += letters.ab;
            entry.letters.b += letters.b;
            entry.letters.bc += letters.bc;
            entry.letters.c += letters.c;
            entry.letters.d += letters.d;
            entry.letters.f += letters.f;
        }
    }
    by_term
        .into_iter()
        .map(|(term_code, acc)| TermSummary {
            term_code,
            total_grades: acc.total_grades,
            distinct_subjects: acc.subjects.len(),
            campus_gpa: acc.letters.weighted_gpa(),
        })
        .collect()
}

/// Evaluates all configured release gates against `records`.
pub fn evaluate_gates(gates: &[ReleaseGateConfig], records: &[SectionRecord]) -> Vec<GateReport> {
    let summaries = summarize_terms(records);
    gates
        .iter()
        .map(|gate| GateReport {
            name: gate.name.clone(),
            outcome: evaluate_one(&gate.rule, records, &summaries),
        })
        .collect()
}

fn evaluate_one(
    rule: &ReleaseGateRule,
    records: &[SectionRecord],
    summaries: &[TermSummary],
) -> GateOutcome {
    match rule {
        ReleaseGateRule::CountSumIntegrity {
            allow_redacted_zero,
            max_abs_count_diff,
            max_outlier_rate,
            exclude_academic_groups,
        } => eval_count_sum(
            records,
            *allow_redacted_zero,
            *max_abs_count_diff,
            *max_outlier_rate,
            exclude_academic_groups,
        ),
        ReleaseGateRule::GpaRounding {
            max_abs_diff,
            max_outlier_rate,
            scale_by_section_size,
            exclude_academic_groups,
        } => eval_gpa_rounding(
            records,
            *max_abs_diff,
            *max_outlier_rate,
            *scale_by_section_size,
            exclude_academic_groups,
        ),
        ReleaseGateRule::TermVolumeDrift {
            season,
            max_pct_drop,
            max_pct_spike,
        } => eval_volume_drift(summaries, *season, *max_pct_drop, *max_pct_spike),
        ReleaseGateRule::SubjectCoverage {
            season,
            min_subjects,
        } => eval_subject_coverage(summaries, *season, *min_subjects),
        ReleaseGateRule::CampusGpaDrift {
            season,
            max_abs_delta,
        } => eval_campus_gpa_drift(summaries, *season, *max_abs_delta),
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "section counts are far below 2^53"
)]
fn eval_count_sum(
    records: &[SectionRecord],
    allow_redacted_zero: bool,
    max_abs_count_diff: u32,
    max_outlier_rate: Share,
    exclude_academic_groups: &[String],
) -> GateOutcome {
    let mut by_term: BTreeMap<TermCode, (u64, u64)> = BTreeMap::new();
    let mut excluded = 0_u64;
    let mut failures = Vec::new();
    for rec in records {
        if exclude_academic_groups
            .iter()
            .any(|g| g.eq_ignore_ascii_case(&rec.academic_group_code))
        {
            excluded += 1;
            continue;
        }
        let entry = by_term.entry(rec.term_code).or_default();
        entry.0 += 1;
        match rec.reporting {
            SectionReporting::Redacted => {
                if !allow_redacted_zero && rec.num_grades == 0 {
                    entry.1 += 1;
                    failures.push(format!("{} redacted with num_grades=0", rec.key()));
                }
            }
            SectionReporting::Reported {
                letters,
                non_letters,
                ..
            } => {
                let summed = letters.total() + non_letters.total();
                let diff = summed.abs_diff(rec.num_grades);
                if diff > max_abs_count_diff {
                    entry.1 += 1;
                    failures.push(format!(
                        "{} summed={} != num_grades={} (diff={diff})",
                        rec.key(),
                        summed,
                        rec.num_grades
                    ));
                }
            }
        }
    }
    let total_checked: u64 = by_term.values().map(|(c, _)| *c).sum();
    let worst_term = by_term
        .iter()
        .map(|(t, (c, f))| {
            (
                *t,
                if *c == 0 { 0.0 } else { *f as f64 / *c as f64 },
                *f,
                *c,
            )
        })
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let (worst_rate, worst_desc) = match worst_term {
        Some((t, r, f, c)) => (
            r,
            format!("worst term {} ({f}/{c} = {:.3}%)", t.raw(), r * 100.0),
        ),
        None => (0.0, "no terms".to_owned()),
    };
    let excl_note = if excluded > 0 {
        format!(
            ", excluded {excluded} [{}]",
            exclude_academic_groups.join(",")
        )
    } else {
        String::new()
    };
    let measured = format!(
        "{} / {total_checked} total; {worst_desc}{excl_note}",
        failures.len()
    );
    let bound = format!(
        "<= +-{} count (per-term rate <= {:.2}%)",
        max_abs_count_diff,
        max_outlier_rate.get() * 100.0
    );
    if worst_rate <= max_outlier_rate.get() {
        GateOutcome::Passed { measured, bound }
    } else {
        GateOutcome::Failed {
            measured,
            bound,
            examples: failures.into_iter().take(10).collect(),
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "section counts and letter totals are far below 2^53"
)]
fn eval_gpa_rounding(
    records: &[SectionRecord],
    max_abs_diff: Tolerance,
    max_outlier_rate: Share,
    scale_by_section_size: bool,
    exclude_academic_groups: &[String],
) -> GateOutcome {
    let mut by_term: BTreeMap<TermCode, (u64, u64)> = BTreeMap::new();
    let mut excluded = 0_u64;
    let mut max_seen = 0.0_f64;
    let mut failures = Vec::new();
    for rec in records {
        if exclude_academic_groups
            .iter()
            .any(|g| g.eq_ignore_ascii_case(&rec.academic_group_code))
        {
            excluded += 1;
            continue;
        }
        if let SectionReporting::Reported {
            reported_gpa: Some(reported),
            letters,
            ..
        } = rec.reporting
            && let Some(computed) = letters.weighted_gpa()
        {
            let entry = by_term.entry(rec.term_code).or_default();
            entry.0 += 1;
            let diff = (computed.get() - reported.get()).abs();
            if diff > max_seen {
                max_seen = diff;
            }
            let effective_tol = if scale_by_section_size && letters.total() > 0 {
                max_abs_diff.get().max(0.5 / f64::from(letters.total()))
            } else {
                max_abs_diff.get()
            };
            if diff > effective_tol {
                entry.1 += 1;
                failures.push(format!(
                    "{} computed={:.4} reported={:.4} diff={:.4} tol={:.4}",
                    rec.key(),
                    computed.get(),
                    reported.get(),
                    diff,
                    effective_tol
                ));
            }
        }
    }
    let total_checked: u64 = by_term.values().map(|(c, _)| *c).sum();
    let worst_term = by_term
        .iter()
        .map(|(t, (c, f))| {
            (
                *t,
                if *c == 0 { 0.0 } else { *f as f64 / *c as f64 },
                *f,
                *c,
            )
        })
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let (worst_rate, worst_desc) = match worst_term {
        Some((t, r, f, c)) => (
            r,
            format!("worst term {} ({f}/{c} = {:.2}%)", t.raw(), r * 100.0),
        ),
        None => (0.0, "no terms".to_owned()),
    };
    let excl_note = if excluded > 0 {
        format!(
            ", excluded {excluded} [{}]",
            exclude_academic_groups.join(",")
        )
    } else {
        String::new()
    };
    let measured = format!(
        "{} / {total_checked} total (max diff {max_seen:.4}); {worst_desc}{excl_note}",
        failures.len()
    );
    let bound = format!(
        "<= {:.4}{} (per-term rate <= {:.2}%)",
        max_abs_diff.get(),
        if scale_by_section_size {
            " or 0.5/N"
        } else {
            ""
        },
        max_outlier_rate.get() * 100.0
    );
    if worst_rate <= max_outlier_rate.get() {
        GateOutcome::Passed { measured, bound }
    } else {
        GateOutcome::Failed {
            measured,
            bound,
            examples: failures.into_iter().take(10).collect(),
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "grade volume counts are far below 2^53"
)]
fn eval_volume_drift(
    summaries: &[TermSummary],
    season: Season,
    max_pct_drop: Tolerance,
    max_pct_spike: Tolerance,
) -> GateOutcome {
    let seasonal: Vec<&TermSummary> = summaries
        .iter()
        .filter(|s| s.term_code.season() == season && s.total_grades > 0)
        .collect();
    let (Some(latest), prev_slice) = (
        seasonal.last(),
        seasonal.get(..seasonal.len().saturating_sub(1)),
    ) else {
        return GateOutcome::SkippedNoBaseline {
            reason: format!("no {season} terms found"),
        };
    };
    let prev_slice = prev_slice.unwrap_or(&[]);
    if prev_slice.is_empty() {
        return GateOutcome::SkippedNoBaseline {
            reason: format!(
                "only 1 {season} term ({}), no prior baseline",
                latest.term_code
            ),
        };
    }
    let window = &prev_slice[prev_slice.len().saturating_sub(3)..];
    let baseline_avg =
        window.iter().map(|s| s.total_grades as f64).sum::<f64>() / (window.len() as f64);
    let pct_change = ((latest.total_grades as f64 - baseline_avg) / baseline_avg) * 100.0;
    let bound = format!("-{:.1}%..+{:.1}%", max_pct_drop.get(), max_pct_spike.get());
    let measured = format!(
        "{} {} grades ({:+.1}% vs prior {} avg {:.0})",
        latest.term_code,
        latest.total_grades,
        pct_change,
        window.len(),
        baseline_avg
    );
    if pct_change < -max_pct_drop.get() || pct_change > max_pct_spike.get() {
        GateOutcome::Failed {
            measured: measured.clone(),
            bound,
            examples: vec![measured],
        }
    } else {
        GateOutcome::Passed { measured, bound }
    }
}

fn eval_subject_coverage(
    summaries: &[TermSummary],
    season: Season,
    min_subjects: u32,
) -> GateOutcome {
    let Some(latest) = summaries
        .iter()
        .rev()
        .find(|s| s.term_code.season() == season)
    else {
        return GateOutcome::SkippedNoBaseline {
            reason: format!("no {season} terms found"),
        };
    };
    let measured = format!(
        "{} has {} subjects",
        latest.term_code, latest.distinct_subjects
    );
    let bound = format!(">= {min_subjects} subjects");
    if latest.distinct_subjects < (min_subjects as usize) {
        GateOutcome::Failed {
            measured: measured.clone(),
            bound,
            examples: vec![measured],
        }
    } else {
        GateOutcome::Passed { measured, bound }
    }
}

#[expect(clippy::cast_precision_loss, reason = "window size is at most 3 terms")]
fn eval_campus_gpa_drift(
    summaries: &[TermSummary],
    season: Season,
    max_abs_delta: Tolerance,
) -> GateOutcome {
    let seasonal: Vec<(&TermSummary, Gpa)> = summaries
        .iter()
        .filter(|s| s.term_code.season() == season)
        .filter_map(|s| s.campus_gpa.map(|gpa| (s, gpa)))
        .collect();
    if seasonal.len() < 2 {
        return GateOutcome::SkippedNoBaseline {
            reason: format!("fewer than 2 graded {season} terms"),
        };
    }
    let (latest, latest_gpa) = seasonal[seasonal.len() - 1];
    let prev = &seasonal[..seasonal.len() - 1];
    let window = &prev[prev.len().saturating_sub(3)..];
    let baseline_gpa = window.iter().map(|(_, g)| g.get()).sum::<f64>() / (window.len() as f64);
    let delta = (latest_gpa.get() - baseline_gpa).abs();
    let measured = format!(
        "{} GPA {:.3} (delta {:.3} vs prior {} avg {:.3})",
        latest.term_code,
        latest_gpa.get(),
        delta,
        window.len(),
        baseline_gpa
    );
    let bound = format!("<= {:.3}", max_abs_delta.get());
    if delta > max_abs_delta.get() {
        GateOutcome::Failed {
            measured: measured.clone(),
            bound,
            examples: vec![measured],
        }
    } else {
        GateOutcome::Passed { measured, bound }
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;
    use crate::domain::types::NonLetterCounts;

    fn sample_section(
        term: u16,
        subject: &str,
        a: u32,
        b: u32,
        reported_gpa: f64,
    ) -> SectionRecord {
        SectionRecord {
            term_code: TermCode::parse(term).unwrap(),
            academic_group_code: "L&S".to_owned(),
            subject_code: subject.to_owned(),
            subject_abbreviation: subject.to_owned(),
            course_number: "101".to_owned(),
            course_name: "Intro".to_owned(),
            section: "001".to_owned(),
            section_extra: String::new(),
            num_grades: a + b,
            reporting: SectionReporting::Reported {
                reported_gpa: Some(Gpa::new(reported_gpa).unwrap()),
                letters: LetterCounts {
                    a,
                    b,
                    ..LetterCounts::default()
                },
                non_letters: NonLetterCounts::default(),
            },
            pdf_page: None,
            source_ref: "test.csv:1".to_owned(),
        }
    }

    #[gtest]
    fn gpa_rounding_gate_flags_mismatched_registrar_gpa() {
        let records = vec![
            sample_section(1264, "266", 10, 10, 3.500),
            sample_section(1264, "600", 10, 10, 3.900),
        ];
        let gates = vec![ReleaseGateConfig {
            name: "gpa".to_owned(),
            rule: ReleaseGateRule::GpaRounding {
                max_abs_diff: Tolerance::new(0.005).unwrap(),
                max_outlier_rate: Share::new(0.0).unwrap(),
                scale_by_section_size: false,
                exclude_academic_groups: Vec::new(),
            },
        }];
        let reports = evaluate_gates(&gates, &records);
        expect_that!(reports[0].passed(), eq(false));
    }
}
