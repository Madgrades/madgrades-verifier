//! Reads `madgrades-course-data/clean/grades/*.csv` into validated domain
//! `SectionRecord`s.

use std::{fs, path::Path};

use serde::Deserialize;
use thiserror::Error;

use crate::domain::types::{
    Gpa, LetterCounts, NonLetterCounts, PdfPage, SectionRecord, SectionReporting, TermCode,
    TypeError,
};

#[derive(Debug, Error)]
pub enum CsvSourceError {
    #[error("failed reading directory {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("CSV parse error in {path}: {source}")]
    Csv {
        path: String,
        #[source]
        source: csv::Error,
    },
    #[error("invalid domain value in {path}: {source}")]
    Domain {
        path: String,
        #[source]
        source: TypeError,
    },
    #[error("invalid integer '{value}' for column '{column}' in {path}")]
    InvalidInt {
        path: String,
        column: &'static str,
        value: String,
    },
    #[error("invalid ave_gpa '{value}' in {path}")]
    InvalidGpa { path: String, value: String },
}

#[derive(Debug, Deserialize)]
struct RawGradeRow {
    term_code: u16,
    #[serde(default)]
    academic_group_code: String,
    subject_code: String,
    subject_abbreviation: String,
    course_number: String,
    course_name: String,
    section: String,
    section_extra: String,
    num_grades: u32,
    redacted: String,
    ave_gpa: String,
    a_count: String,
    ab_count: String,
    b_count: String,
    bc_count: String,
    c_count: String,
    d_count: String,
    f_count: String,
    s_count: String,
    u_count: String,
    cr_count: String,
    n_count: String,
    p_count: String,
    i_count: String,
    nw_count: String,
    nr_count: String,
    other_count: String,
    source: String,
}

fn parse_u32_strict(raw: &str, column: &'static str, path: &Path) -> Result<u32, CsvSourceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    trimmed
        .parse::<u32>()
        .map_err(|_| CsvSourceError::InvalidInt {
            path: path.display().to_string(),
            column,
            value: trimmed.to_owned(),
        })
}

fn parse_pdf_page(source: &str) -> Option<PdfPage> {
    let idx = source.find("(page ")?;
    let rest = &source[idx + 6..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let num = digits.parse::<u32>().ok()?;
    PdfPage::new(num).ok()
}

/// Loads every `*.csv` file in `dir` in deterministic filename order.
pub fn load_grades_dir(dir: &Path) -> Result<Vec<SectionRecord>, CsvSourceError> {
    let mut files = Vec::new();
    let entries = fs::read_dir(dir).map_err(|source| CsvSourceError::Io {
        path: dir.display().to_string(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| CsvSourceError::Io {
            path: dir.display().to_string(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("csv") {
            files.push(path);
        }
    }
    files.sort();

    let mut records = Vec::new();
    for path in files {
        let mut rdr = csv::Reader::from_path(&path).map_err(|source| CsvSourceError::Csv {
            path: path.display().to_string(),
            source,
        })?;
        for row_result in rdr.deserialize::<RawGradeRow>() {
            let row = row_result.map_err(|source| CsvSourceError::Csv {
                path: path.display().to_string(),
                source,
            })?;
            let term_code =
                TermCode::parse(row.term_code).map_err(|source| CsvSourceError::Domain {
                    path: path.display().to_string(),
                    source,
                })?;
            let is_redacted = row.redacted.trim().eq_ignore_ascii_case("true");
            let reporting = if is_redacted {
                SectionReporting::Redacted
            } else {
                let reported_gpa = if row.ave_gpa.trim().is_empty() {
                    None
                } else {
                    let trimmed = row.ave_gpa.trim();
                    let parsed =
                        trimmed
                            .parse::<f64>()
                            .map_err(|_| CsvSourceError::InvalidGpa {
                                path: path.display().to_string(),
                                value: trimmed.to_owned(),
                            })?;
                    // UW Law uses a 4.3-point scale; non-Law sections must stay in 0.0..=4.0.
                    if row.academic_group_code.trim().eq_ignore_ascii_case("LAW")
                        && (0.0..=4.3).contains(&parsed)
                    {
                        Gpa::new(parsed).ok()
                    } else {
                        Some(Gpa::new(parsed).map_err(|_| CsvSourceError::InvalidGpa {
                            path: path.display().to_string(),
                            value: trimmed.to_owned(),
                        })?)
                    }
                };
                SectionReporting::Reported {
                    reported_gpa,
                    letters: LetterCounts {
                        a: parse_u32_strict(&row.a_count, "a_count", &path)?,
                        ab: parse_u32_strict(&row.ab_count, "ab_count", &path)?,
                        b: parse_u32_strict(&row.b_count, "b_count", &path)?,
                        bc: parse_u32_strict(&row.bc_count, "bc_count", &path)?,
                        c: parse_u32_strict(&row.c_count, "c_count", &path)?,
                        d: parse_u32_strict(&row.d_count, "d_count", &path)?,
                        f: parse_u32_strict(&row.f_count, "f_count", &path)?,
                    },
                    non_letters: NonLetterCounts {
                        s: parse_u32_strict(&row.s_count, "s_count", &path)?,
                        u: parse_u32_strict(&row.u_count, "u_count", &path)?,
                        cr: parse_u32_strict(&row.cr_count, "cr_count", &path)?,
                        n: parse_u32_strict(&row.n_count, "n_count", &path)?,
                        p: parse_u32_strict(&row.p_count, "p_count", &path)?,
                        i: parse_u32_strict(&row.i_count, "i_count", &path)?,
                        nw: parse_u32_strict(&row.nw_count, "nw_count", &path)?,
                        nr: parse_u32_strict(&row.nr_count, "nr_count", &path)?,
                        other: parse_u32_strict(&row.other_count, "other_count", &path)?,
                    },
                }
            };
            let pdf_page = parse_pdf_page(&row.source);
            records.push(SectionRecord {
                term_code,
                academic_group_code: row.academic_group_code.trim().to_owned(),
                subject_code: row.subject_code.trim().to_owned(),
                subject_abbreviation: row.subject_abbreviation.trim().to_owned(),
                course_number: row.course_number.trim().to_owned(),
                course_name: row.course_name.trim().to_owned(),
                section: row.section.trim().to_owned(),
                section_extra: row.section_extra.trim().to_owned(),
                num_grades: row.num_grades,
                reporting,
                pdf_page,
                source_ref: row.source.trim().to_owned(),
            });
        }
    }
    Ok(records)
}
