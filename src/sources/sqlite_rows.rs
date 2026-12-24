//! Compares every grade row in `course-db.sqlite` with its CSV row, so two
//! errors that cancel out in a term's totals still show.

use std::fmt;

use sqlx::{Row as _, SqliteConnection, sqlite::SqliteRow};

use crate::domain::{
    gates::{GateOutcome, GateReport},
    types::{LetterCounts, NonLetterCounts, SectionRecord, SectionReporting},
};

/// How many differing rows a report shows.
const EXAMPLES: usize = 10;

/// Everything both sides say about one section's grades. Sorting both sides
/// and walking them together pairs equal rows, whatever order each came in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GradeRow {
    term: u16,
    subject: String,
    course: String,
    section: String,
    section_extra: String,
    academic_group: String,
    num_grades: u32,
    pdf_page: Option<u32>,
    /// `None` for a redacted section.
    reported: Option<Reported>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Reported {
    /// The Registrar prints three decimals.
    gpa_thousandths: Option<i64>,
    /// A, AB, B, BC, C, D, F.
    letters: [u32; 7],
    /// S, U, CR, N, P, I, NW, NR, other.
    non_letters: [u32; 9],
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a GPA in thousandths is at most a few thousand"
)]
fn thousandths(gpa: f64) -> i64 {
    (gpa * 1000.0).round() as i64
}

impl From<&SectionRecord> for GradeRow {
    fn from(rec: &SectionRecord) -> Self {
        let reported = match rec.reporting {
            SectionReporting::Redacted => None,
            SectionReporting::Reported {
                reported_gpa,
                letters:
                    LetterCounts {
                        a,
                        ab,
                        b,
                        bc,
                        c,
                        d,
                        f,
                    },
                non_letters:
                    NonLetterCounts {
                        s,
                        u,
                        cr,
                        n,
                        p,
                        i,
                        nw,
                        nr,
                        other,
                    },
            } => Some(Reported {
                gpa_thousandths: reported_gpa.map(|gpa| thousandths(gpa.get())),
                letters: [a, ab, b, bc, c, d, f],
                non_letters: [s, u, cr, n, p, i, nw, nr, other],
            }),
        };
        Self {
            term: rec.term_code.raw(),
            subject: rec.subject_code.clone(),
            course: rec.course_number.clone(),
            section: rec.section.clone(),
            section_extra: rec.section_extra.clone(),
            academic_group: rec.academic_group_code.clone(),
            num_grades: rec.num_grades,
            pdf_page: rec.pdf_page.map(crate::domain::types::PdfPage::get),
            reported,
        }
    }
}

fn count(row: &SqliteRow, column: &str) -> Result<u32, sqlx::Error> {
    // A blank count reads as 0, as in the CSVs.
    Ok(row.try_get::<Option<u32>, _>(column)?.unwrap_or(0))
}

fn from_sqlite(row: &SqliteRow) -> Result<GradeRow, sqlx::Error> {
    let text = |column: &str| -> Result<String, sqlx::Error> {
        Ok(row
            .try_get::<Option<String>, _>(column)?
            .unwrap_or_default())
    };
    let reported = if row.try_get::<bool, _>("redacted")? {
        None
    } else {
        Some(Reported {
            gpa_thousandths: row.try_get::<Option<f64>, _>("ave_gpa")?.map(thousandths),
            letters: [
                count(row, "a_count")?,
                count(row, "ab_count")?,
                count(row, "b_count")?,
                count(row, "bc_count")?,
                count(row, "c_count")?,
                count(row, "d_count")?,
                count(row, "f_count")?,
            ],
            non_letters: [
                count(row, "s_count")?,
                count(row, "u_count")?,
                count(row, "cr_count")?,
                count(row, "n_count")?,
                count(row, "p_count")?,
                count(row, "i_count")?,
                count(row, "nw_count")?,
                count(row, "nr_count")?,
                count(row, "other_count")?,
            ],
        })
    };
    Ok(GradeRow {
        term: row.try_get("term_code")?,
        subject: text("subject_code")?,
        course: text("course_number")?,
        section: text("section")?,
        section_extra: text("section_extra")?,
        academic_group: text("academic_group_code")?,
        num_grades: row.try_get("num_grades")?,
        pdf_page: row.try_get("pdf_page")?,
        reported,
    })
}

impl fmt::Display for GradeRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}-{} section {}{} [{}] page {:?}: {} grades, ",
            self.term,
            self.subject,
            self.course,
            self.section,
            self.section_extra,
            self.academic_group,
            self.pdf_page,
            self.num_grades,
        )?;
        match &self.reported {
            None => f.write_str("redacted"),
            Some(r) => write!(
                f,
                "GPA {:?}, A..F {:?}, S..other {:?}",
                r.gpa_thousandths, r.letters, r.non_letters
            ),
        }
    }
}

/// The rows only one side has, each marked with its side.
fn differences(mut csv: Vec<GradeRow>, mut db: Vec<GradeRow>) -> Vec<String> {
    csv.sort_unstable();
    db.sort_unstable();
    let (mut csv, mut db) = (csv.iter().peekable(), db.iter().peekable());
    let mut found = Vec::new();
    loop {
        match (csv.peek(), db.peek()) {
            (Some(c), Some(d)) if c == d => {
                csv.next();
                db.next();
            }
            (Some(c), Some(d)) if c < d => {
                found.push(format!("only in the CSVs: {c}"));
                csv.next();
            }
            (Some(c), None) => {
                found.push(format!("only in the CSVs: {c}"));
                csv.next();
            }
            (_, Some(d)) => {
                found.push(format!("only in the database: {d}"));
                db.next();
            }
            (None, None) => return found,
        }
    }
}

/// Checks that the database has every CSV row exactly once, the same in every
/// field, and no other.
pub(super) async fn check_rows_match(
    conn: &mut SqliteConnection,
    records: &[SectionRecord],
) -> Result<GateReport, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT term_code, subject_code, course_number, section, section_extra,
                academic_group_code, num_grades, redacted, ave_gpa, pdf_page,
                a_count, ab_count, b_count, bc_count, c_count, d_count, f_count,
                s_count, u_count, cr_count, n_count, p_count, i_count,
                nw_count, nr_count, other_count
         FROM grades",
    )
    .fetch_all(&mut *conn)
    .await?;
    let db = rows
        .iter()
        .map(from_sqlite)
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = differences(records.iter().map(GradeRow::from).collect(), db);
    let outcome = if found.is_empty() {
        GateOutcome::Passed {
            measured: format!("{} rows the same in every field", records.len()),
            bound: "0 rows differ".to_owned(),
        }
    } else {
        let measured = format!("{} rows on one side only", found.len());
        found.truncate(EXAMPLES);
        GateOutcome::Failed {
            measured,
            bound: "0 rows differ".to_owned(),
            examples: found,
        }
    };
    Ok(GateReport {
        name: "sqlite_csv_rows_match".to_owned(),
        outcome,
    })
}

/// Checks that each grade row is linked to a course offering that was listed
/// under the row's own subject and number that term.
pub(super) async fn check_course_links(
    conn: &mut SqliteConnection,
) -> Result<GateReport, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT g.term_code, g.subject_code, g.course_number, g.section
         FROM grades g
         WHERE g.course_offering_id IS NOT NULL
           AND NOT EXISTS (
             SELECT 1 FROM offerings o
             WHERE o.course_offering_id = g.course_offering_id
               AND o.term_code = g.term_code
               AND o.subject_code = g.subject_code
               AND o.course_number = g.course_number)
         ORDER BY g.term_code, g.subject_code, g.course_number, g.section",
    )
    .fetch_all(&mut *conn)
    .await?;
    let bound = "0 rows on another course".to_owned();
    let outcome = if rows.is_empty() {
        GateOutcome::Passed {
            measured: "every linked row is on its own course".to_owned(),
            bound,
        }
    } else {
        let examples = rows
            .iter()
            .take(EXAMPLES)
            .map(|row| {
                Ok(format!(
                    "{} {}-{} section {}",
                    row.try_get::<i64, _>(0)?,
                    row.try_get::<String, _>(1)?,
                    row.try_get::<String, _>(2)?,
                    row.try_get::<String, _>(3)?,
                ))
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        GateOutcome::Failed {
            measured: format!("{} rows on another course", rows.len()),
            bound,
            examples,
        }
    };
    Ok(GateReport {
        name: "sqlite_grade_course_links".to_owned(),
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    fn row(section: &str, letters: [u32; 7]) -> GradeRow {
        GradeRow {
            term: 1264,
            subject: "266".to_owned(),
            course: "252".to_owned(),
            section: section.to_owned(),
            section_extra: String::new(),
            academic_group: "L&S".to_owned(),
            num_grades: letters.iter().sum(),
            pdf_page: Some(12),
            reported: Some(Reported {
                gpa_thousandths: Some(3500),
                letters,
                non_letters: [0; 9],
            }),
        }
    }

    const ONE: [u32; 7] = [10, 0, 10, 0, 0, 0, 0];
    const TWO: [u32; 7] = [0, 10, 0, 10, 0, 0, 0];

    #[gtest]
    fn the_same_rows_in_another_order_match() {
        let csv = vec![row("001", ONE), row("002", TWO)];
        let db = vec![row("002", TWO), row("001", ONE)];
        expect_that!(differences(csv, db), is_empty());
    }

    #[gtest]
    fn two_sections_with_swapped_grades_differ() {
        let csv = vec![row("001", ONE), row("002", TWO)];
        let db = vec![row("001", TWO), row("002", ONE)];
        expect_that!(differences(csv, db), len(eq(4)));
    }

    #[gtest]
    fn a_row_stored_twice_differs() {
        let csv = vec![row("001", ONE)];
        let db = vec![row("001", ONE), row("001", ONE)];
        expect_that!(
            differences(csv, db),
            elements_are![starts_with("only in the database")]
        );
    }

    #[gtest]
    fn a_missing_row_differs() {
        let csv = vec![row("001", ONE), row("002", TWO)];
        let db = vec![row("001", ONE)];
        expect_that!(
            differences(csv, db),
            elements_are![starts_with("only in the CSVs")]
        );
    }
}
