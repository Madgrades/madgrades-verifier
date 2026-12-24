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
    /// `None` for a redacted section; `sqlite_redacted_null_invariant` checks
    /// that the database gives nothing away about those.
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

/// The count a NULL stands for in a report: no section has this many grades,
/// so a count the build lost differs from the CSV's, even from a 0.
const LOST: u32 = u32::MAX;

fn count(row: &SqliteRow, column: &str) -> Result<u32, sqlx::Error> {
    Ok(row.try_get::<Option<u32>, _>(column)?.unwrap_or(LOST))
}

fn from_sqlite(row: &SqliteRow) -> Result<GradeRow, sqlx::Error> {
    let text = |column: &str| -> Result<String, sqlx::Error> {
        Ok(row
            .try_get::<Option<String>, _>(column)?
            .unwrap_or_default())
    };
    let academic_group = text("academic_group_code")?;
    let is_law = academic_group.eq_ignore_ascii_case("LAW");
    let reported = if row.try_get::<bool, _>("redacted")? {
        None
    } else {
        Some(Reported {
            // The Law School's scale goes to 4.3; the CSV reader drops its GPAs over 4.0.
            gpa_thousandths: row
                .try_get::<Option<f64>, _>("ave_gpa")?
                .filter(|gpa| *gpa <= 4.0 || !is_law)
                .map(thousandths),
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
        academic_group,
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

/// Checks that the database has every CSV row exactly once, with the same
/// section, grades, GPA and PDF page, and no other.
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
            measured: format!(
                "{} rows with the same section, grades, GPA and PDF page",
                records.len()
            ),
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

    use sqlx::Connection as _;

    use super::*;
    use crate::domain::types::{Gpa, PdfPage, TermCode};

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

    fn record(reporting: SectionReporting) -> SectionRecord {
        SectionRecord {
            term_code: TermCode::parse(1264).unwrap(),
            academic_group_code: "L&S".to_owned(),
            subject_code: "266".to_owned(),
            subject_abbreviation: "COMP SCI".to_owned(),
            course_number: "252".to_owned(),
            course_name: "Intro".to_owned(),
            section: "001".to_owned(),
            section_extra: String::new(),
            num_grades: 20,
            reporting,
            pdf_page: Some(PdfPage::new(12).unwrap()),
            source_ref: String::new(),
        }
    }

    fn reported() -> SectionRecord {
        record(SectionReporting::Reported {
            reported_gpa: Some(Gpa::new(3.5).unwrap()),
            letters: LetterCounts {
                a: 10,
                b: 10,
                ..LetterCounts::default()
            },
            non_letters: NonLetterCounts::default(),
        })
    }

    /// A database with one row matching `reported()`, after `change`.
    async fn database(change: &str) -> SqliteConnection {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let setup = "CREATE TABLE grades (term_code INTEGER, subject_code TEXT, course_number TEXT,
               section TEXT, section_extra TEXT, academic_group_code TEXT, num_grades INTEGER,
               redacted INTEGER, ave_gpa REAL, pdf_page INTEGER, a_count INTEGER, ab_count INTEGER,
               b_count INTEGER, bc_count INTEGER, c_count INTEGER, d_count INTEGER, f_count INTEGER,
               s_count INTEGER, u_count INTEGER, cr_count INTEGER, n_count INTEGER, p_count INTEGER,
               i_count INTEGER, nw_count INTEGER, nr_count INTEGER, other_count INTEGER,
               course_offering_id TEXT);
             INSERT INTO grades VALUES (1264, '266', '252', '001', NULL, 'L&S', 20, 0, 3.5, 12,
               10, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 'cs252');
             CREATE TABLE offerings (term_code INTEGER, subject_code TEXT, course_number TEXT,
               course_offering_id TEXT);
             INSERT INTO offerings VALUES (1264, '266', '252', 'cs252'), (1264, '266', '300', 'cs300');";
        sqlx::raw_sql(setup).execute(&mut conn).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(change.to_owned()))
            .execute(&mut conn)
            .await
            .unwrap();
        conn
    }

    fn passed(gate: &GateReport) -> bool {
        matches!(gate.outcome, GateOutcome::Passed { .. })
    }

    async fn rows_match(change: &str, csv: SectionRecord) -> bool {
        passed(
            &check_rows_match(&mut database(change).await, &[csv])
                .await
                .unwrap(),
        )
    }

    #[gtest]
    #[tokio::test]
    async fn a_row_matches_its_csv_row_only_when_nothing_changed() {
        expect_that!(rows_match("", reported()).await, eq(true));
        for change in [
            "UPDATE grades SET a_count = 9, ab_count = 1",
            "UPDATE grades SET ab_count = NULL",
            "UPDATE grades SET s_count = 1",
            "UPDATE grades SET ave_gpa = 3.499",
            "UPDATE grades SET ave_gpa = NULL",
            "UPDATE grades SET num_grades = 21",
            "UPDATE grades SET section_extra = 'A'",
            "UPDATE grades SET pdf_page = 13",
            "UPDATE grades SET redacted = 1",
            "DELETE FROM grades",
        ] {
            expect_that!(rows_match(change, reported()).await, eq(false), "{change}");
        }
    }

    #[gtest]
    #[tokio::test]
    async fn a_redacted_row_matches_a_redacted_csv_row() {
        let redact =
            "UPDATE grades SET redacted = 1, ave_gpa = NULL, a_count = NULL, b_count = NULL";
        expect_that!(
            rows_match(redact, record(SectionReporting::Redacted)).await,
            eq(true)
        );
    }

    #[gtest]
    #[tokio::test]
    async fn a_grade_row_on_another_course_fails() {
        let mut own = database("").await;
        expect_that!(
            passed(&check_course_links(&mut own).await.unwrap()),
            eq(true)
        );
        let mut other = database("UPDATE grades SET course_offering_id = 'cs300'").await;
        expect_that!(
            passed(&check_course_links(&mut other).await.unwrap()),
            eq(false)
        );
    }
}
