//! Stage 1 primary-source checksum: parses the `Grand Total` row from the last
//! page of each UW-Madison Registrar grade distribution PDF and verifies:
//! 1. Exact grade count conservation: `SUM(num_grades) == Grand Total` (0 diff).
//! 2. Provable mathematical GPA bracket given exact redacted (`***`) + unmapped
//!    Law student counts `U`: `S / (N + U) <= pdf_gpa <= (S + 4*U) / (N + U)`.
//! 3. Provable per-column `A%..F%` bracket:
//!    `g_obs / T <= pdf_g_pct / 100 <= (g_obs + U) / T` (+/- 0.15% PDF rounding).
//!
//! Four PDFs print `#Name?` in their `Grand Total` row. One still has the count;
//! in the others the `University Total` row, always slightly above the
//! `Grand Total`, bounds it instead.

use std::{
    collections::{BTreeMap, BTreeSet},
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
    #[error("no readable total row on last page of {}", path.display())]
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

/// What a Registrar PDF's last page gives to check a term against.
#[derive(Clone, Debug, PartialEq)]
pub enum PdfTotal {
    Grand(PdfGrandTotal),
    /// The `Grand Total` row has its grade count, then `#Name?`.
    GrandCountOnly(u64),
    /// The whole `Grand Total` row is `#Name?`; this is the grade count of the
    /// `University Total` row.
    UniversityOnly(u64),
}

/// How far below the `University Total` a term's grade count may be. In the 56
/// PDFs that print both rows, the `Grand Total` is 0% to 0.8% below it.
const MAX_BELOW_UNIVERSITY: f64 = 0.01;

/// Parses the last page's total: the `Grand Total`, or the `University Total`
/// when the `Grand Total` row is there but unreadable.
pub fn parse_total(page_text: &str) -> Option<PdfTotal> {
    if let Some(grand) = parse_grand_total_line(page_text) {
        return Some(PdfTotal::Grand(grand));
    }
    let grand = page_text
        .lines()
        .filter_map(|line| line.split_once("Grand Total"))
        .find(|(_, rest)| rest.contains("Name?"))?
        .1;
    if let Some(count) = grand.split('#').next().and_then(|n| n.trim().parse().ok()) {
        return Some(PdfTotal::GrandCountOnly(count));
    }
    let line = page_text
        .lines()
        .find_map(|line| line.split_once("University Total"))?
        .1;
    let count = line.split_whitespace().next()?.replace(',', "");
    Some(PdfTotal::UniversityOnly(count.parse().ok()?))
}

/// Checks a term's grade count against its PDF's `University Total`.
#[expect(
    clippy::cast_precision_loss,
    reason = "term grade counts are far below 2^53"
)]
fn verify_term_against_university_total(
    term_code: TermCode,
    term_records: &[&SectionRecord],
    university: u64,
) -> Result<(), String> {
    let csv: u64 = term_records.iter().map(|r| u64::from(r.num_grades)).sum();
    let low = university as f64 * (1.0 - MAX_BELOW_UNIVERSITY);
    if csv > university || (csv as f64) < low {
        return Err(format!(
            "term {}: SUM(num_grades)={csv} not within 1% below the PDF University Total {university}",
            term_code.raw()
        ));
    }
    Ok(())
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

/// Extracts the total row from the last page of `pdf_path` via
/// `pdfinfo` + `pdftotext`.
pub fn read_pdf_total(pdf_path: &Path) -> Result<PdfTotal, PdfTotalError> {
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
    parse_total(&stdout).ok_or_else(|| PdfTotalError::MissingGrandTotal {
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

/// Fall and spring terms between the first and last in `terms` that aren't in it.
fn missing_terms(terms: &BTreeSet<TermCode>) -> Vec<u16> {
    let (Some(first), Some(last)) = (terms.first(), terms.last()) else {
        return Vec::new();
    };
    (first.raw()..=last.raw())
        .filter(|raw| matches!(raw % 10, 2 | 4))
        .filter(|raw| !terms.iter().any(|term| term.raw() == *raw))
        .collect()
}

/// Checks every term against the totals on its PDF's last page. A term without
/// a PDF fails, as does a fall or spring missing between two terms.
pub fn check_pdf_grand_totals(pdf_dir: &Path, records: &[SectionRecord]) -> GateReport {
    let mut by_term: BTreeMap<TermCode, Vec<&SectionRecord>> = BTreeMap::new();
    for rec in records {
        by_term.entry(rec.term_code).or_default().push(rec);
    }

    let mut checked = 0_usize;
    let mut count_only = Vec::new();
    let mut university_only = Vec::new();
    let mut failures: Vec<String> = missing_terms(&by_term.keys().copied().collect())
        .into_iter()
        .map(|raw| format!("term {raw}: no CSV rows"))
        .collect();
    for (term, rows) in by_term {
        let Some(pdf_path) = locate_term_pdf(pdf_dir, term) else {
            failures.push(format!("term {}: no PDF", term.raw()));
            continue;
        };
        checked += 1;
        let result = match read_pdf_total(&pdf_path) {
            Ok(PdfTotal::Grand(total)) => verify_term_against_pdf_total(term, &rows, &total),
            Ok(PdfTotal::GrandCountOnly(total)) => {
                count_only.push(term.raw().to_string());
                let csv: u64 = rows.iter().map(|r| u64::from(r.num_grades)).sum();
                if csv == total {
                    Ok(())
                } else {
                    Err(format!(
                        "term {}: SUM(num_grades)={csv} != PDF Grand Total {total}",
                        term.raw()
                    ))
                }
            }
            Ok(PdfTotal::UniversityOnly(total)) => {
                university_only.push(term.raw().to_string());
                verify_term_against_university_total(term, &rows, total)
            }
            Err(err) => Err(err.to_string()),
        };
        failures.extend(result.err());
    }

    let outcome = if failures.is_empty() && checked > 0 {
        GateOutcome::Passed {
            measured: format!(
                "{} term PDFs exact Grand Total + provable A..F/GPA brackets; count only: [{}]; within 1% of University Total: [{}]",
                checked - count_only.len() - university_only.len(),
                count_only.join(", "),
                university_only.join(", ")
            ),
            bound: "0 count diff + exact redacted brackets".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("{} problems; read {checked} term PDFs", failures.len()),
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

    const UNREADABLE: &str = "\
        University Total     151575      3.285       38.6    19.0     18.3\n\
        Grand Total          #Name?      #Name?      Name?   Name?    Name?\n";

    #[test]
    fn reads_the_university_total_when_the_grand_total_is_unreadable() {
        assert_eq!(
            parse_total(UNREADABLE),
            Some(PdfTotal::UniversityOnly(151_575))
        );
    }

    #[test]
    fn reads_the_grand_total_count_printed_before_name() {
        let page = UNREADABLE.replace("Total          #Name?", "Total     153853#Name?");
        assert_eq!(parse_total(&page), Some(PdfTotal::GrandCountOnly(153_853)));
    }

    #[test]
    fn a_page_without_a_grand_total_row_has_no_total() {
        assert_eq!(parse_total("University Total 151575 3.285"), None);
    }

    #[test]
    fn bounds_a_term_by_the_university_total() {
        let term = TermCode::parse(1064).unwrap();
        let check =
            |grades| verify_term_against_university_total(term, &[&section(1064, grades)], 151_575);
        assert!(check(151_226).is_ok());
        assert!(check(151_576).is_err());
        // A subject dropped.
        assert!(check(145_000).is_err());
    }

    #[test]
    fn finds_a_fall_or_spring_missing_between_terms() {
        let terms = |raw: &[u16]| {
            raw.iter()
                .map(|t| TermCode::parse(*t).unwrap())
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(missing_terms(&terms(&[1152, 1154, 1164])), vec![1162]);
        assert_eq!(
            missing_terms(&terms(&[994, 1002, 1004, 1006, 1012])),
            Vec::<u16>::new()
        );
    }

    #[test]
    fn a_term_without_a_pdf_fails() {
        let dir = tempfile::tempdir().unwrap();
        let gate = check_pdf_grand_totals(dir.path(), &[section(1264, 20)]);
        assert!(matches!(gate.outcome, GateOutcome::Failed { .. }));
    }

    fn section(term: u16, num_grades: u32) -> SectionRecord {
        SectionRecord {
            term_code: TermCode::parse(term).unwrap(),
            academic_group_code: "L&S".to_owned(),
            subject_code: "266".to_owned(),
            subject_abbreviation: "COMP SCI".to_owned(),
            course_number: "300".to_owned(),
            course_name: "Test".to_owned(),
            section: "001".to_owned(),
            section_extra: String::new(),
            num_grades,
            reporting: SectionReporting::Redacted,
            pdf_page: None,
            source_ref: String::new(),
        }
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
            section_extra: String::new(),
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
