//! Stage 1 primary-source checksum: parses the `Grand Total` row from the last
//! page of each UW-Madison Registrar grade distribution PDF and verifies:
//! 1. Exact grade count conservation: `SUM(num_grades) == Grand Total` (0 diff).
//! 2. Provable mathematical GPA bracket given exact redacted (`***`) + unmapped
//!    Law student counts `U`: `S / (N + U) <= pdf_gpa <= (S + 4*U) / (N + U)`.
//! 3. Provable per-column `A%..F%` bracket:
//!    `g_obs / T <= pdf_g_pct / 100 <= (g_obs + U) / T` (+/- 0.15% PDF rounding).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

use thiserror::Error;

use crate::domain::{
    gates::{GateOutcome, GateReport},
    types::{Gpa, SectionRecord, SectionReporting, TermCode},
};

#[derive(Debug, Error)]
pub enum PdfTotalError {
    #[error("pdfinfo failed for {}: {detail}", path.display())]
    PdfInfo { path: PathBuf, detail: String },
    #[error("pdftotext failed for {}: {detail}", path.display())]
    PdfToText { path: PathBuf, detail: String },
    #[error("Grand Total row not found on last page of {}", path.display())]
    MissingGrandTotal { path: PathBuf },
}

/// Parsed `Grand Total` summary row from the last page of a Registrar PDF.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfGrandTotal {
    pub total_grades: u64,
    pub ave_gpa: Gpa,
    /// Percentages (0.0..=100.0) for `[A, AB, B, BC, C, D, F]`.
    pub letter_pcts: [f64; 7],
}

fn parse_pct_token(tok: &str) -> Option<f64> {
    if tok == "." {
        Some(0.0)
    } else {
        tok.parse::<f64>().ok()
    }
}

/// Pure parser for the Registrar PDF last-page `Grand Total` line.
pub fn parse_grand_total_line(page_text: &str) -> Option<PdfGrandTotal> {
    for line in page_text.lines() {
        let Some(idx) = line.find("Grand Total") else {
            continue;
        };
        let rest = &line[idx + "Grand Total".len()..];
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.len() < 9 {
            continue;
        }
        let total_grades = tokens[0].replace(',', "").parse::<u64>().ok()?;
        let ave_gpa = Gpa::new(tokens[1].parse::<f64>().ok()?).ok()?;
        let mut letter_pcts = [0.0_f64; 7];
        for (slot, tok) in letter_pcts.iter_mut().zip(&tokens[2..9]) {
            *slot = parse_pct_token(tok)?;
        }
        return Some(PdfGrandTotal {
            total_grades,
            ave_gpa,
            letter_pcts,
        });
    }
    None
}

fn locate_term_pdf(pdf_dir: &Path, term_code: TermCode) -> Option<PathBuf> {
    let raw = term_code.raw();
    [
        pdf_dir.join(format!("{raw}-PDGR.pdf")),
        pdf_dir.join(format!("{raw}.pdf")),
        pdf_dir.join(format!("grades-{raw}.pdf")),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Extracts the `Grand Total` row from the last page of `pdf_path` via
/// `pdfinfo` + `pdftotext`.
pub fn read_pdf_grand_total(pdf_path: &Path) -> Result<PdfGrandTotal, PdfTotalError> {
    let info = Command::new("pdfinfo")
        .arg(pdf_path)
        .output()
        .map_err(|e| PdfTotalError::PdfInfo {
            path: pdf_path.to_path_buf(),
            detail: e.to_string(),
        })?;
    if !info.status.success() {
        return Err(PdfTotalError::PdfInfo {
            path: pdf_path.to_path_buf(),
            detail: String::from_utf8_lossy(&info.stderr).into_owned(),
        });
    }
    let pages_str = String::from_utf8_lossy(&info.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("Pages:"))
        .map_or("", str::trim)
        .to_owned();
    if pages_str.is_empty() {
        return Err(PdfTotalError::PdfInfo {
            path: pdf_path.to_path_buf(),
            detail: "missing Pages field".to_owned(),
        });
    }

    let text = Command::new("pdftotext")
        .args(["-f", &pages_str, "-l", &pages_str, "-layout"])
        .arg(pdf_path)
        .arg("-")
        .output()
        .map_err(|e| PdfTotalError::PdfToText {
            path: pdf_path.to_path_buf(),
            detail: e.to_string(),
        })?;
    if !text.status.success() {
        return Err(PdfTotalError::PdfToText {
            path: pdf_path.to_path_buf(),
            detail: String::from_utf8_lossy(&text.stderr).into_owned(),
        });
    }
    let stdout = String::from_utf8_lossy(&text.stdout);
    parse_grand_total_line(&stdout).ok_or_else(|| PdfTotalError::MissingGrandTotal {
        path: pdf_path.to_path_buf(),
    })
}

/// Pure mathematical verification of one term's extracted CSV rows against the
/// Registrar PDF's `Grand Total` line.
#[expect(
    clippy::cast_precision_loss,
    reason = "term grade counts are far below 2^53"
)]
pub fn verify_term_against_pdf_total(
    term_code: TermCode,
    term_records: &[&SectionRecord],
    pdf: &PdfGrandTotal,
) -> Result<(), String> {
    let mut csv_total_grades = 0_u64;
    let mut unmapped_grades = 0_u64; // redacted + unmapped LAW grades
    let mut bucket_counts = [0_u64; 7]; // A, AB, B, BC, C, D, F

    for rec in term_records {
        let num = u64::from(rec.num_grades);
        csv_total_grades += num;
        match rec.reporting {
            SectionReporting::Redacted => unmapped_grades += num,
            SectionReporting::Reported {
                letters,
                non_letters,
                ..
            } => {
                bucket_counts[0] += u64::from(letters.a);
                bucket_counts[1] += u64::from(letters.ab);
                bucket_counts[2] += u64::from(letters.b);
                bucket_counts[3] += u64::from(letters.bc);
                bucket_counts[4] += u64::from(letters.c);
                bucket_counts[5] += u64::from(letters.d);
                bucket_counts[6] += u64::from(letters.f);
                let accounted = u64::from(letters.total() + non_letters.total());
                if num > accounted {
                    unmapped_grades += num - accounted;
                }
            }
        }
    }

    if csv_total_grades != pdf.total_grades {
        return Err(format!(
            "term {}: SUM(num_grades)={csv_total_grades} != PDF Grand Total {}",
            term_code.raw(),
            pdf.total_grades
        ));
    }

    let letter_n: u64 = bucket_counts.iter().sum();
    if letter_n > 0 {
        let points = (bucket_counts[0] as f64) * 4.0
            + (bucket_counts[1] as f64) * 3.5
            + (bucket_counts[2] as f64) * 3.0
            + (bucket_counts[3] as f64) * 2.5
            + (bucket_counts[4] as f64) * 2.0
            + (bucket_counts[5] as f64) * 1.0;
        let denom = (letter_n + unmapped_grades) as f64;
        let gpa_min = points / denom - 0.005;
        let gpa_max = (points + 4.0 * (unmapped_grades as f64)) / denom + 0.005;
        if pdf.ave_gpa.get() < gpa_min || pdf.ave_gpa.get() > gpa_max {
            return Err(format!(
                "term {}: PDF GPA {:.3} outside provable bracket [{gpa_min:.3}, {gpa_max:.3}]",
                term_code.raw(),
                pdf.ave_gpa.get()
            ));
        }
    }

    let t = pdf.total_grades as f64;
    let u = unmapped_grades as f64;
    let labels = ["A", "AB", "B", "BC", "C", "D", "F"];
    for (idx, (&obs, &pdf_pct)) in bucket_counts.iter().zip(&pdf.letter_pcts).enumerate() {
        let low = (obs as f64 / t) * 100.0 - 0.15;
        let high = ((obs as f64 + u) / t) * 100.0 + 0.15;
        if pdf_pct < low || pdf_pct > high {
            return Err(format!(
                "term {}: PDF {}%={pdf_pct:.1}% outside provable bracket [{low:.2}%, {high:.2}%]",
                term_code.raw(),
                labels[idx]
            ));
        }
    }

    Ok(())
}

/// Checks every term that has a PDF under `pdf_dir` against its last-page
/// `Grand Total` row.
pub fn check_pdf_grand_totals(pdf_dir: &Path, records: &[SectionRecord]) -> GateReport {
    let mut by_term: BTreeMap<TermCode, Vec<&SectionRecord>> = BTreeMap::new();
    for rec in records {
        by_term.entry(rec.term_code).or_default().push(rec);
    }

    let mut checked = 0_usize;
    let mut failures = Vec::new();
    for (term, rows) in by_term {
        let Some(pdf_path) = locate_term_pdf(pdf_dir, term) else {
            continue;
        };
        checked += 1;
        match read_pdf_grand_total(&pdf_path) {
            Ok(total) => {
                if let Err(msg) = verify_term_against_pdf_total(term, &rows, &total) {
                    failures.push(msg);
                }
            }
            Err(err) => failures.push(err.to_string()),
        }
    }

    let outcome = if checked == 0 {
        GateOutcome::SkippedNoBaseline {
            reason: format!("no matching term PDFs found in {}", pdf_dir.display()),
        }
    } else if failures.is_empty() {
        GateOutcome::Passed {
            measured: format!("{checked} term PDFs exact Grand Total + provable A..F/GPA brackets"),
            bound: "0 count diff + exact redacted brackets".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!(
                "{} / {checked} term PDFs failed Grand Total check",
                failures.len()
            ),
            bound: "0 count diff + exact redacted brackets".to_owned(),
            examples: failures.into_iter().take(10).collect(),
        }
    };
    GateReport {
        name: "pdf_grand_total_checksum".to_owned(),
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::types::{LetterCounts, NonLetterCounts};

    #[test]
    fn parses_real_spring_2026_grand_total_line() {
        let text = "                                      Grand Total     196021   3.504    54.9       14.8       11.0        4.2       3.8       1.2       0.7       5.7       0.0";
        let gt = parse_grand_total_line(text).unwrap();
        assert_eq!(gt.total_grades, 196_021);
        assert!((gt.ave_gpa.get() - 3.504).abs() < 1e-6);
        assert!((gt.letter_pcts[0] - 54.9).abs() < 1e-6);
        assert!((gt.letter_pcts[6] - 0.7).abs() < 1e-6);
    }

    #[test]
    fn catches_c_to_d_column_shift_against_grand_total_bracket() {
        let pdf = PdfGrandTotal {
            total_grades: 100,
            ave_gpa: Gpa::new(3.0).unwrap(),
            letter_pcts: [50.0, 0.0, 0.0, 0.0, 50.0, 0.0, 0.0],
        };
        // Shifted 50 C's into D's -> D observed is 50% while PDF printed D=0.0%.
        let shifted = SectionRecord {
            term_code: TermCode::parse(1032).unwrap(),
            academic_group_code: "L&S".to_owned(),
            subject_code: "266".to_owned(),
            subject_abbreviation: "COMP SCI".to_owned(),
            course_number: "300".to_owned(),
            course_name: "Test".to_owned(),
            section: "001".to_owned(),
            num_grades: 100,
            reporting: SectionReporting::Reported {
                reported_gpa: Some(Gpa::new(3.0).unwrap()),
                letters: LetterCounts {
                    a: 50,
                    d: 50,
                    ..LetterCounts::default()
                },
                non_letters: NonLetterCounts::default(),
            },
            pdf_page: None,
            source_ref: String::new(),
        };
        let res = verify_term_against_pdf_total(TermCode::parse(1032).unwrap(), &[&shifted], &pdf);
        assert!(res.is_err());
    }
}
