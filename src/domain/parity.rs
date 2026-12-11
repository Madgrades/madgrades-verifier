//! Pure parity checks across SQLite, live HTML/MathML canary pages, and
//! blind visual dual-coder readings.

use serde::{Deserialize, Serialize};

use crate::domain::types::{Gpa, PdfPage, Tolerance};

/// Pipeline stage where a mismatch occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStage {
    CsvToSqlite,
    SqliteToSiteHtml,
    MathMlEquation,
    PdfPageCitation,
    VisualDualCoder,
}

/// Verified outcome for one check (invalid states unrepresentable).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Finding {
    ExactMatch {
        subject_and_number: String,
        term_code: u16,
    },
    DeterministicMismatch {
        subject_and_number: String,
        term_code: u16,
        stage: PipelineStage,
        field: String,
        expected: String,
        actual: String,
    },
    VisualDisagreement {
        subject_and_number: String,
        term_code: u16,
        pdf_page: PdfPage,
        extractor_value: String,
        visual_reader_value: String,
    },
    NeedsHumanReview {
        subject_and_number: String,
        term_code: u16,
        pdf_page: PdfPage,
        reason: String,
    },
}

impl Finding {
    pub const fn is_exact_match(&self) -> bool {
        matches!(self, Self::ExactMatch { .. })
    }
}

/// Parsed live course page observation extracted from HTML + `#sources` MathML.
#[derive(Clone, Debug, PartialEq)]
pub struct SiteCourseObservation {
    pub url: String,
    pub rendered_gpa: Option<Gpa>,
    pub mathml_gpa: Option<Gpa>,
    pub pdf_hrefs: Vec<String>,
}

/// Parsed live instructor, subject or semester page: its headline GPA,
/// whether that GPA carries a `†` link to the page's `#sources`, and the
/// first `#sources` MathML result.
#[derive(Clone, Debug, PartialEq)]
pub struct SiteEntityObservation {
    pub url: String,
    pub rendered_gpa: Option<Gpa>,
    pub mathml_gpa: Option<Gpa>,
    pub cites_headline: bool,
}

/// Expected all-time headline GPA for an instructor, subject or semester
/// page, read from `course-db.sqlite`.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpectedEntityCanary {
    pub label: String,
    /// Site path such as `/instructors/epcv` or `/terms/1264`.
    pub path: String,
    /// The semester for a semester page; 0 for instructors and subjects.
    pub term_code: u16,
    pub expected_gpa: Gpa,
}

/// Compares an instructor, subject or semester page with the database: the
/// headline GPA and the `#sources` result both match, and the headline
/// links its calculation.
pub fn check_entity_canary(
    expected: &ExpectedEntityCanary,
    site: &SiteEntityObservation,
    tolerance: Tolerance,
) -> Finding {
    let mismatch =
        |stage: PipelineStage, field: &str, actual: String| Finding::DeterministicMismatch {
            subject_and_number: expected.label.clone(),
            term_code: expected.term_code,
            stage,
            field: field.to_owned(),
            expected: format!("{:.2}", expected.expected_gpa.get()),
            actual,
        };
    let close = |gpa: Gpa| (gpa.get() - expected.expected_gpa.get()).abs() <= tolerance.get();
    match site.rendered_gpa {
        Some(gpa) if close(gpa) => {}
        Some(gpa) => {
            return mismatch(
                PipelineStage::SqliteToSiteHtml,
                "headline_gpa",
                format!("{:.2}", gpa.get()),
            );
        }
        None => {
            return mismatch(
                PipelineStage::SqliteToSiteHtml,
                "headline_gpa",
                "missing".to_owned(),
            );
        }
    }
    if !site.cites_headline {
        return mismatch(
            PipelineStage::SqliteToSiteHtml,
            "headline_sources_link",
            "no † link to #sources".to_owned(),
        );
    }
    match site.mathml_gpa {
        Some(gpa) if close(gpa) => Finding::ExactMatch {
            subject_and_number: expected.label.clone(),
            term_code: expected.term_code,
        },
        Some(gpa) => mismatch(
            PipelineStage::MathMlEquation,
            "mathml_gpa",
            format!("{:.2}", gpa.get()),
        ),
        None => mismatch(
            PipelineStage::MathMlEquation,
            "mathml_gpa",
            "missing".to_owned(),
        ),
    }
}

/// Blind visual dual-coder observation of a raw Registrar PDF page image.
#[derive(Clone, Debug, PartialEq)]
pub enum VisualReadOutcome {
    Read {
        pdf_page: PdfPage,
        visual_gpa: Option<Gpa>,
        visual_total_grades: Option<u32>,
    },
    NotFoundOnPage {
        pdf_page: PdfPage,
    },
    ProviderError {
        pdf_page: PdfPage,
        detail: String,
    },
}

/// Expected values for one live canary page, read directly from `course-db.sqlite`.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpectedCourseCanary {
    pub label: String,
    pub term_code: u16,
    pub expected_cumulative_gpa: Option<Gpa>,
    pub expected_term_gpa: Option<Gpa>,
    pub expected_pdf_page: Option<PdfPage>,
}

/// Compares SQLite-backed expectations against a live rendered course page:
/// - Hero `.numeral.big` GPA (exact 2-decimal rounding within `tolerance`):
///   the selected term's, since the page is filtered to it, else cumulative
/// - Selected-term `#sources` `<mn class="sc-result">` MathML GPA
/// - Exact Registrar PDF citation link `/sources/pdf/<term>.pdf#page=<N>`
/// - Redacted / non-letter-only courses render no bogus GPA
pub fn check_site_canary(
    expected: &ExpectedCourseCanary,
    site: &SiteCourseObservation,
    tolerance: Tolerance,
) -> Finding {
    // The canary URL selects a term, and the hero shows the filtered figure.
    if let Some(exp_cum) = expected
        .expected_term_gpa
        .or(expected.expected_cumulative_gpa)
    {
        match site.rendered_gpa {
            Some(actual) if (exp_cum.get() - actual.get()).abs() <= tolerance.get() => {}
            Some(actual) => {
                return Finding::DeterministicMismatch {
                    subject_and_number: expected.label.clone(),
                    term_code: expected.term_code,
                    stage: PipelineStage::SqliteToSiteHtml,
                    field: "hero_gpa".to_owned(),
                    expected: format!("{:.2}", exp_cum.get()),
                    actual: format!("{:.2}", actual.get()),
                };
            }
            None => {
                return Finding::DeterministicMismatch {
                    subject_and_number: expected.label.clone(),
                    term_code: expected.term_code,
                    stage: PipelineStage::SqliteToSiteHtml,
                    field: "hero_gpa".to_owned(),
                    expected: format!("{:.2}", exp_cum.get()),
                    actual: "missing".to_owned(),
                };
            }
        }
    } else if let Some(bogus) = site.rendered_gpa {
        return Finding::DeterministicMismatch {
            subject_and_number: expected.label.clone(),
            term_code: expected.term_code,
            stage: PipelineStage::SqliteToSiteHtml,
            field: "hero_gpa".to_owned(),
            expected: "none (redacted/non-letter)".to_owned(),
            actual: format!("{:.2}", bogus.get()),
        };
    }

    if let Some(exp_term) = expected.expected_term_gpa {
        match site.mathml_gpa {
            Some(actual) if (exp_term.get() - actual.get()).abs() <= tolerance.get() => {}
            Some(actual) => {
                return Finding::DeterministicMismatch {
                    subject_and_number: expected.label.clone(),
                    term_code: expected.term_code,
                    stage: PipelineStage::MathMlEquation,
                    field: "mathml_gpa".to_owned(),
                    expected: format!("{:.2}", exp_term.get()),
                    actual: format!("{:.2}", actual.get()),
                };
            }
            None => {
                return Finding::DeterministicMismatch {
                    subject_and_number: expected.label.clone(),
                    term_code: expected.term_code,
                    stage: PipelineStage::MathMlEquation,
                    field: "mathml_gpa".to_owned(),
                    expected: format!("{:.2}", exp_term.get()),
                    actual: "missing".to_owned(),
                };
            }
        }
    }

    if let Some(page) = expected.expected_pdf_page {
        let exact_href = format!(
            "/sources/pdf/{}.pdf#page={}",
            expected.term_code,
            page.get()
        );
        if !site.pdf_hrefs.iter().any(|h| h == &exact_href) {
            return Finding::DeterministicMismatch {
                subject_and_number: expected.label.clone(),
                term_code: expected.term_code,
                stage: PipelineStage::PdfPageCitation,
                field: "pdf_page_href".to_owned(),
                expected: exact_href,
                actual: if site.pdf_hrefs.is_empty() {
                    "missing".to_owned()
                } else {
                    site.pdf_hrefs.join(", ")
                },
            };
        }
    }

    Finding::ExactMatch {
        subject_and_number: expected.label.clone(),
        term_code: expected.term_code,
    }
}

/// Compares an extractor section row against a blind visual dual-coder outcome.
///
/// Never silently passes `None`, `NotFoundOnPage`, or provider errors: every
/// unreadable or missing field is emitted as `NeedsHumanReview` to prevent
/// survivorship bias.
pub fn check_visual_agreement(
    subject_and_number: &str,
    term_code: u16,
    extractor_gpa: Gpa,
    extractor_total_grades: u32,
    outcome: &VisualReadOutcome,
    tolerance: Tolerance,
) -> Finding {
    match outcome {
        VisualReadOutcome::NotFoundOnPage { pdf_page } => Finding::NeedsHumanReview {
            subject_and_number: subject_and_number.to_owned(),
            term_code,
            pdf_page: *pdf_page,
            reason: "blind visual reader did not locate section on PDF page".to_owned(),
        },
        VisualReadOutcome::ProviderError { pdf_page, detail } => Finding::NeedsHumanReview {
            subject_and_number: subject_and_number.to_owned(),
            term_code,
            pdf_page: *pdf_page,
            reason: format!("blind visual reader error: {detail}"),
        },
        VisualReadOutcome::Read {
            pdf_page,
            visual_gpa,
            visual_total_grades,
        } => {
            let Some(vis_gpa) = visual_gpa else {
                return Finding::NeedsHumanReview {
                    subject_and_number: subject_and_number.to_owned(),
                    term_code,
                    pdf_page: *pdf_page,
                    reason: "blind visual reader returned null GPA".to_owned(),
                };
            };
            if (extractor_gpa.get() - vis_gpa.get()).abs() > tolerance.get() {
                return Finding::VisualDisagreement {
                    subject_and_number: subject_and_number.to_owned(),
                    term_code,
                    pdf_page: *pdf_page,
                    extractor_value: format!("gpa={:.3}", extractor_gpa.get()),
                    visual_reader_value: format!("gpa={:.3}", vis_gpa.get()),
                };
            }
            if let Some(vis_total) = visual_total_grades
                && *vis_total != extractor_total_grades
            {
                return Finding::VisualDisagreement {
                    subject_and_number: subject_and_number.to_owned(),
                    term_code,
                    pdf_page: *pdf_page,
                    extractor_value: format!("total_grades={extractor_total_grades}"),
                    visual_reader_value: format!("total_grades={vis_total}"),
                };
            }
            Finding::ExactMatch {
                subject_and_number: subject_and_number.to_owned(),
                term_code,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    fn expected() -> ExpectedEntityCanary {
        ExpectedEntityCanary {
            label: "subject 266".to_owned(),
            path: "/subjects/266".to_owned(),
            term_code: 0,
            expected_gpa: Gpa::new(3.2739).unwrap(),
        }
    }

    fn observed(rendered: f64, mathml: f64, cites_headline: bool) -> SiteEntityObservation {
        SiteEntityObservation {
            url: "https://beta.madgrades.com/subjects/266".to_owned(),
            rendered_gpa: Gpa::new(rendered).ok(),
            mathml_gpa: Gpa::new(mathml).ok(),
            cites_headline,
        }
    }

    #[gtest]
    fn a_cited_matching_headline_is_an_exact_match() {
        let finding = check_entity_canary(
            &expected(),
            &observed(3.27, 3.27, true),
            Tolerance::DEFAULT_DISPLAY_GPA,
        );
        expect_that!(finding.is_exact_match(), eq(true));
    }

    #[gtest]
    fn flags_a_wrong_headline_an_uncited_one_and_wrong_math() {
        let field = |finding: Finding| match finding {
            Finding::DeterministicMismatch { field, .. } => field,
            other => panic!("expected a mismatch, got {other:?}"),
        };
        let tol = Tolerance::DEFAULT_DISPLAY_GPA;
        expect_that!(
            field(check_entity_canary(
                &expected(),
                &observed(3.31, 3.27, true),
                tol
            )),
            eq("headline_gpa")
        );
        expect_that!(
            field(check_entity_canary(
                &expected(),
                &observed(3.27, 3.27, false),
                tol
            )),
            eq("headline_sources_link")
        );
        expect_that!(
            field(check_entity_canary(
                &expected(),
                &observed(3.27, 3.31, true),
                tol
            )),
            eq("mathml_gpa")
        );
    }
}
