//! Stage 2: 100% exact CSV -> `course-db.sqlite` census and conservation laws
//! via `sqlx`, plus deterministic canary selection directly from `course-db.sqlite`
//! (zero duplicated cross-listing heuristics).

use std::{collections::BTreeMap, path::Path};

use sqlx::{Connection as _, Row as _, SqliteConnection};
use thiserror::Error;

use crate::domain::{
    gates::{GateOutcome, GateReport},
    parity::{ExpectedCourseCanary, ExpectedEntityCanary},
    types::{Gpa, LetterCounts, PdfPage, SectionRecord, SectionReporting},
};

#[derive(Debug, Error)]
pub enum SqliteCensusError {
    #[error("failed to query course-db.sqlite: {0}")]
    Sqlx(#[from] sqlx::Error),
}

/// One live canary course-term selected directly from `course-db.sqlite`.
#[derive(Clone, Debug)]
pub struct SqliteCourseCanary {
    pub course_code: String,
    pub expected: ExpectedCourseCanary,
}

#[derive(Default, PartialEq, Eq)]
struct CsvTermTotals {
    rows: i64,
    a: i64,
    ab: i64,
    b: i64,
    bc: i64,
    c: i64,
    d: i64,
    f: i64,
    non_letters: i64,
    redacted: i64,
}

fn summarize_csv_by_term(records: &[SectionRecord]) -> BTreeMap<u16, CsvTermTotals> {
    let mut map: BTreeMap<u16, CsvTermTotals> = BTreeMap::new();
    for rec in records {
        let entry = map.entry(rec.term_code.raw()).or_default();
        entry.rows += 1;
        match rec.reporting {
            SectionReporting::Redacted => entry.redacted += 1,
            SectionReporting::Reported {
                letters,
                non_letters,
                ..
            } => {
                entry.a += i64::from(letters.a);
                entry.ab += i64::from(letters.ab);
                entry.b += i64::from(letters.b);
                entry.bc += i64::from(letters.bc);
                entry.c += i64::from(letters.c);
                entry.d += i64::from(letters.d);
                entry.f += i64::from(letters.f);
                entry.non_letters += i64::from(non_letters.total());
            }
        }
    }
    map
}

/// Runs 100% exact census checks comparing `records` (from `clean/grades/*.csv`)
/// against `course-db.sqlite` and its materialized views (`mv_course`,
/// `mv_course_terms`, `mv_subject`, `mv_instructor`).
pub async fn run_sqlite_census(
    db_path: &Path,
    records: &[SectionRecord],
) -> Result<Vec<GateReport>, SqliteCensusError> {
    let url = format!("sqlite://{}?mode=ro", db_path.display());
    let mut conn = SqliteConnection::connect(&url).await?;
    let mut gates = Vec::new();

    gates.push(check_csv_to_sqlite_term_conservation(&mut conn, records).await?);
    gates.push(check_redacted_null_invariant(&mut conn).await?);
    gates.push(check_small_section_redaction(&mut conn).await?);
    gates.push(check_unlinked_grade_budget(&mut conn, 25).await?);
    gates.push(check_mv_course_conservation(&mut conn).await?);
    gates.push(check_mv_course_terms_conservation(&mut conn).await?);
    gates.push(check_mv_subject_conservation(&mut conn).await?);
    gates.push(check_mv_instructor_exact_dedup(&mut conn).await?);

    conn.close().await?;
    Ok(gates)
}

async fn check_csv_to_sqlite_term_conservation(
    conn: &mut SqliteConnection,
    records: &[SectionRecord],
) -> Result<GateReport, SqliteCensusError> {
    let csv_totals = summarize_csv_by_term(records);
    let rows = sqlx::query(
        "SELECT term_code,
                COUNT(*) AS row_cnt,
                COALESCE(SUM(COALESCE(a_count,0)), 0) AS a_sum,
                COALESCE(SUM(COALESCE(ab_count,0)), 0) AS ab_sum,
                COALESCE(SUM(COALESCE(b_count,0)), 0) AS b_sum,
                COALESCE(SUM(COALESCE(bc_count,0)), 0) AS bc_sum,
                COALESCE(SUM(COALESCE(c_count,0)), 0) AS c_sum,
                COALESCE(SUM(COALESCE(d_count,0)), 0) AS d_sum,
                COALESCE(SUM(COALESCE(f_count,0)), 0) AS f_sum,
                COALESCE(SUM(COALESCE(s_count,0)+COALESCE(u_count,0)+COALESCE(cr_count,0)+
                             COALESCE(n_count,0)+COALESCE(p_count,0)+COALESCE(i_count,0)+
                             COALESCE(nw_count,0)+COALESCE(nr_count,0)+COALESCE(other_count,0)), 0) AS non_letters,
                COALESCE(SUM(CASE WHEN redacted = 1 THEN 1 ELSE 0 END), 0) AS redacted_cnt
         FROM grades
         GROUP BY term_code
         ORDER BY term_code",
    )
    .fetch_all(&mut *conn)
    .await?;

    let mut db_totals: BTreeMap<u16, CsvTermTotals> = BTreeMap::new();
    for row in rows {
        let term: i64 = row.try_get("term_code")?;
        if let Ok(term_u16) = u16::try_from(term) {
            db_totals.insert(
                term_u16,
                CsvTermTotals {
                    rows: row.try_get("row_cnt")?,
                    a: row.try_get("a_sum")?,
                    ab: row.try_get("ab_sum")?,
                    b: row.try_get("b_sum")?,
                    bc: row.try_get("bc_sum")?,
                    c: row.try_get("c_sum")?,
                    d: row.try_get("d_sum")?,
                    f: row.try_get("f_sum")?,
                    non_letters: row.try_get("non_letters")?,
                    redacted: row.try_get("redacted_cnt")?,
                },
            );
        }
    }

    let mut mismatches = Vec::new();
    for (term, csv) in &csv_totals {
        match db_totals.get(term) {
            None => mismatches.push(format!("term {term} missing in course-db.sqlite")),
            Some(db) if csv != db => {
                mismatches.push(format!(
                    "term {term}: csv(rows={}, a={}, f={}, nl={}, red={}) != db(rows={}, a={}, f={}, nl={}, red={})",
                    csv.rows, csv.a, csv.f, csv.non_letters, csv.redacted,
                    db.rows, db.a, db.f, db.non_letters, db.redacted
                ));
            }
            Some(_) => {}
        }
    }
    for term in db_totals.keys() {
        if !csv_totals.contains_key(term) {
            mismatches.push(format!("term {term} extra in course-db.sqlite"));
        }
    }

    let outcome = if mismatches.is_empty() {
        GateOutcome::Passed {
            measured: format!(
                "{} terms, {} sections exact per-column match (a..f + non-letter)",
                csv_totals.len(),
                records.len()
            ),
            bound: "0 diffs (100% census)".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("{} term mismatches", mismatches.len()),
            bound: "0 diffs (100% census)".to_owned(),
            examples: mismatches.into_iter().take(10).collect(),
        }
    };
    Ok(GateReport {
        name: "sqlite_csv_term_conservation".to_owned(),
        outcome,
    })
}

async fn check_small_section_redaction(
    conn: &mut SqliteConnection,
) -> Result<GateReport, SqliteCensusError> {
    let rows = sqlx::query(
        "SELECT term_code, COUNT(*) AS unredacted
         FROM grades
         WHERE num_grades > 0 AND num_grades < 5 AND redacted = 0
         GROUP BY term_code
         ORDER BY term_code",
    )
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(GateReport {
            name: "sqlite_small_section_redaction".to_owned(),
            outcome: GateOutcome::Passed {
                measured: "0 unredacted N < 5 sections".to_owned(),
                bound: "0".to_owned(),
            },
        });
    }
    let mut total = 0_i64;
    let mut terms = Vec::new();
    for row in rows {
        let term: i64 = row.try_get("term_code")?;
        let cnt: i64 = row.try_get("unredacted")?;
        total += cnt;
        terms.push(format!("{term} ({cnt})"));
    }
    Ok(GateReport {
        name: "sqlite_small_section_redaction".to_owned(),
        outcome: GateOutcome::Failed {
            measured: format!(
                "{total} unredacted N < 5 rows in terms: {}",
                terms.join(", ")
            ),
            bound: "0".to_owned(),
            examples: terms,
        },
    })
}

async fn check_redacted_null_invariant(
    conn: &mut SqliteConnection,
) -> Result<GateReport, SqliteCensusError> {
    let bad: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM grades
         WHERE redacted = 1
           AND (a_count IS NOT NULL OR ab_count IS NOT NULL OR b_count IS NOT NULL
                OR bc_count IS NOT NULL OR c_count IS NOT NULL OR d_count IS NOT NULL
                OR f_count IS NOT NULL)",
    )
    .fetch_one(&mut *conn)
    .await?;
    let outcome = if bad == 0 {
        GateOutcome::Passed {
            measured: "0 non-NULL redacted rows".to_owned(),
            bound: "0".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("{bad} redacted rows with non-NULL counts"),
            bound: "0".to_owned(),
            examples: Vec::new(),
        }
    };
    Ok(GateReport {
        name: "sqlite_redacted_null_invariant".to_owned(),
        outcome,
    })
}

async fn check_unlinked_grade_budget(
    conn: &mut SqliteConnection,
    max_unlinked: i64,
) -> Result<GateReport, SqliteCensusError> {
    let unlinked: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM grades WHERE course_offering_id IS NULL")
            .fetch_one(&mut *conn)
            .await?;
    let bound = format!("<= {max_unlinked}");
    let outcome = if unlinked <= max_unlinked {
        GateOutcome::Passed {
            measured: format!("{unlinked} unlinked grade rows"),
            bound,
        }
    } else {
        GateOutcome::Failed {
            measured: format!("{unlinked} unlinked grade rows"),
            bound,
            examples: Vec::new(),
        }
    };
    Ok(GateReport {
        name: "sqlite_unlinked_grade_budget".to_owned(),
        outcome,
    })
}

async fn check_mv_course_conservation(
    conn: &mut SqliteConnection,
) -> Result<GateReport, SqliteCensusError> {
    let mv_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(a_count+ab_count+b_count+bc_count+c_count+d_count+f_count), 0) FROM mv_course",
    )
    .fetch_one(&mut *conn)
    .await?;
    let linked_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(COALESCE(a_count,0)+COALESCE(ab_count,0)+COALESCE(b_count,0)+
                             COALESCE(bc_count,0)+COALESCE(c_count,0)+COALESCE(d_count,0)+
                             COALESCE(f_count,0)), 0)
         FROM grades WHERE course_offering_id IS NOT NULL",
    )
    .fetch_one(&mut *conn)
    .await?;
    let outcome = if mv_sum == linked_sum {
        GateOutcome::Passed {
            measured: format!("{mv_sum} letter grades conserved"),
            bound: "0 diff".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("mv_course={mv_sum} != linked_grades={linked_sum}"),
            bound: "0 diff".to_owned(),
            examples: Vec::new(),
        }
    };
    Ok(GateReport {
        name: "sqlite_mv_course_conservation".to_owned(),
        outcome,
    })
}

async fn check_mv_course_terms_conservation(
    conn: &mut SqliteConnection,
) -> Result<GateReport, SqliteCensusError> {
    let course_terms_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(a_count+ab_count+b_count+bc_count+c_count+d_count+f_count), 0) FROM mv_course_terms",
    )
    .fetch_one(&mut *conn)
    .await?;
    let courses_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(a_count+ab_count+b_count+bc_count+c_count+d_count+f_count), 0) FROM mv_course",
    )
    .fetch_one(&mut *conn)
    .await?;
    let outcome = if course_terms_sum == courses_sum {
        GateOutcome::Passed {
            measured: format!("{course_terms_sum} letter grades conserved"),
            bound: "0 diff".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("mv_course_terms={course_terms_sum} != mv_course={courses_sum}"),
            bound: "0 diff".to_owned(),
            examples: Vec::new(),
        }
    };
    Ok(GateReport {
        name: "sqlite_mv_course_terms_conservation".to_owned(),
        outcome,
    })
}

async fn check_mv_subject_conservation(
    conn: &mut SqliteConnection,
) -> Result<GateReport, SqliteCensusError> {
    let subj_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(a_count+ab_count+b_count+bc_count+c_count+d_count+f_count), 0) FROM mv_subject",
    )
    .fetch_one(&mut *conn)
    .await?;
    let raw_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(COALESCE(a_count,0)+COALESCE(ab_count,0)+COALESCE(b_count,0)+
                             COALESCE(bc_count,0)+COALESCE(c_count,0)+COALESCE(d_count,0)+
                             COALESCE(f_count,0)), 0)
         FROM grades",
    )
    .fetch_one(&mut *conn)
    .await?;
    let outcome = if subj_sum == raw_sum {
        GateOutcome::Passed {
            measured: format!("{subj_sum} letter grades conserved"),
            bound: "0 diff".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("mv_subject={subj_sum} != grades={raw_sum}"),
            bound: "0 diff".to_owned(),
            examples: Vec::new(),
        }
    };
    Ok(GateReport {
        name: "sqlite_mv_subject_conservation".to_owned(),
        outcome,
    })
}

async fn check_mv_instructor_exact_dedup(
    conn: &mut SqliteConnection,
) -> Result<GateReport, SqliteCensusError> {
    let total_instructors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mv_instructor")
        .fetch_one(&mut *conn)
        .await?;
    // Independently recompute instructor letter counts deduplicated at the grade-row
    // grain so LEC+LAB fan-out double-counting cannot slip past Stage 2.
    let mismatches: i64 = sqlx::query_scalar(
        "WITH inst_grades AS (
             SELECT DISTINCT t.instructor_id,
                    g.term_code, g.subject_code, g.course_number, g.section, g.section_extra, g.occurrence,
                    COALESCE(g.a_count,0) AS a_c, COALESCE(g.ab_count,0) AS ab_c,
                    COALESCE(g.b_count,0) AS b_c, COALESCE(g.bc_count,0) AS bc_c,
                    COALESCE(g.c_count,0) AS c_c, COALESCE(g.d_count,0) AS d_c,
                    COALESCE(g.f_count,0) AS f_c
             FROM teachings t
             JOIN grades g
               ON g.term_code = t.term_code
              AND g.subject_code = t.subject_code
              AND g.course_number = t.course_number
              AND g.section = t.section
             WHERE g.redacted = 0
         ),
         recomputed AS (
             SELECT instructor_id,
                    SUM(a_c) AS a_sum, SUM(ab_c) AS ab_sum, SUM(b_c) AS b_sum,
                    SUM(bc_c) AS bc_sum, SUM(c_c) AS c_sum, SUM(d_c) AS d_sum, SUM(f_c) AS f_sum
             FROM inst_grades
             GROUP BY instructor_id
         )
         SELECT COUNT(*)
         FROM mv_instructor m
         LEFT JOIN recomputed r ON r.instructor_id = m.instructor_id
         WHERE m.a_count != COALESCE(r.a_sum, 0)
            OR m.ab_count != COALESCE(r.ab_sum, 0)
            OR m.b_count != COALESCE(r.b_sum, 0)
            OR m.bc_count != COALESCE(r.bc_sum, 0)
            OR m.c_count != COALESCE(r.c_sum, 0)
            OR m.d_count != COALESCE(r.d_sum, 0)
            OR m.f_count != COALESCE(r.f_sum, 0)",
    )
    .fetch_one(&mut *conn)
    .await?;

    let outcome = if mismatches == 0 && total_instructors > 0 {
        GateOutcome::Passed {
            measured: format!(
                "{total_instructors} instructors exact match (0 LEC+LAB fan-out diffs)"
            ),
            bound: "0 diffs".to_owned(),
        }
    } else {
        GateOutcome::Failed {
            measured: format!("{mismatches} / {total_instructors} instructors diverged"),
            bound: "0 diffs".to_owned(),
            examples: Vec::new(),
        }
    };
    Ok(GateReport {
        name: "sqlite_mv_instructor_exact_dedup".to_owned(),
        outcome,
    })
}

fn gpa_from_counts(counts: [i64; 7]) -> Option<Gpa> {
    let letters = LetterCounts {
        a: u32::try_from(counts[0]).unwrap_or(0),
        ab: u32::try_from(counts[1]).unwrap_or(0),
        b: u32::try_from(counts[2]).unwrap_or(0),
        bc: u32::try_from(counts[3]).unwrap_or(0),
        c: u32::try_from(counts[4]).unwrap_or(0),
        d: u32::try_from(counts[5]).unwrap_or(0),
        f: u32::try_from(counts[6]).unwrap_or(0),
    };
    letters.weighted_gpa()
}

fn canary_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<SqliteCourseCanary, sqlx::Error> {
    let code: String = row.try_get("code")?;
    let title: String = row.try_get("title")?;
    let term_raw: i64 = row.try_get("term_code")?;
    let term_code = u16::try_from(term_raw).unwrap_or(0);
    let cum_gpa = gpa_from_counts([
        row.try_get("ca")?,
        row.try_get("cab")?,
        row.try_get("cb")?,
        row.try_get("cbc")?,
        row.try_get("cc")?,
        row.try_get("cd")?,
        row.try_get("cf")?,
    ]);
    let term_gpa = gpa_from_counts([
        row.try_get("ta")?,
        row.try_get("tab")?,
        row.try_get("tb")?,
        row.try_get("tbc")?,
        row.try_get("tc")?,
        row.try_get("td")?,
        row.try_get("tf")?,
    ]);
    let pdf_page = row
        .try_get::<Option<i64>, _>("pdf_page_start")?
        .and_then(|p| u32::try_from(p).ok())
        .and_then(|p| PdfPage::new(p).ok());
    Ok(SqliteCourseCanary {
        course_code: code.clone(),
        expected: ExpectedCourseCanary {
            label: format!("{code} ({title})"),
            term_code,
            expected_cumulative_gpa: cum_gpa,
            expected_term_gpa: term_gpa,
            expected_pdf_page: pdf_page,
        },
    })
}

const CANARY_QUERIES: [&str; 4] = [
    "SELECT c.code, c.title, ct.term_code,
            mc.a_count AS ca, mc.ab_count AS cab, mc.b_count AS cb, mc.bc_count AS cbc,
            mc.c_count AS cc, mc.d_count AS cd, mc.f_count AS cf,
            ct.a_count AS ta, ct.ab_count AS tab, ct.b_count AS tb, ct.bc_count AS tbc,
            ct.c_count AS tc, ct.d_count AS td, ct.f_count AS tf,
            ct.pdf_page_start
     FROM mv_course_terms ct
     JOIN mv_course mc ON mc.course_id = ct.course_id
     JOIN courses c ON c.course_id = ct.course_id
     WHERE ct.term_code >= 1242
       AND (ct.a_count+ct.ab_count+ct.b_count+ct.bc_count+ct.c_count+ct.d_count+ct.f_count) >= 50
       AND ct.pdf_page_start IS NOT NULL
     ORDER BY c.code, ct.term_code DESC
     LIMIT ?",
    "SELECT c.code, c.title, ct.term_code,
            mc.a_count AS ca, mc.ab_count AS cab, mc.b_count AS cb, mc.bc_count AS cbc,
            mc.c_count AS cc, mc.d_count AS cd, mc.f_count AS cf,
            ct.a_count AS ta, ct.ab_count AS tab, ct.b_count AS tb, ct.bc_count AS tbc,
            ct.c_count AS tc, ct.d_count AS td, ct.f_count AS tf,
            ct.pdf_page_start
     FROM mv_course_terms ct
     JOIN mv_course mc ON mc.course_id = ct.course_id
     JOIN courses c ON c.course_id = ct.course_id
     WHERE ct.term_code BETWEEN 1072 AND 1154
       AND (ct.a_count+ct.ab_count+ct.b_count+ct.bc_count+ct.c_count+ct.d_count+ct.f_count) >= 30
       AND ct.pdf_page_start IS NOT NULL
     ORDER BY c.code, ct.term_code DESC
     LIMIT ?",
    "SELECT c.code, c.title, ct.term_code,
            mc.a_count AS ca, mc.ab_count AS cab, mc.b_count AS cb, mc.bc_count AS cbc,
            mc.c_count AS cc, mc.d_count AS cd, mc.f_count AS cf,
            ct.a_count AS ta, ct.ab_count AS tab, ct.b_count AS tb, ct.bc_count AS tbc,
            ct.c_count AS tc, ct.d_count AS td, ct.f_count AS tf,
            ct.pdf_page_start
     FROM mv_course_terms ct
     JOIN mv_course mc ON mc.course_id = ct.course_id
     JOIN courses c ON c.course_id = ct.course_id
     WHERE ct.term_code <= 1064
       AND (ct.a_count+ct.ab_count+ct.b_count+ct.bc_count+ct.c_count+ct.d_count+ct.f_count) >= 20
       AND ct.pdf_page_start IS NOT NULL
     ORDER BY c.code, ct.term_code DESC
     LIMIT ?",
    "SELECT c.code, c.title, ct.term_code,
            mc.a_count AS ca, mc.ab_count AS cab, mc.b_count AS cb, mc.bc_count AS cbc,
            mc.c_count AS cc, mc.d_count AS cd, mc.f_count AS cf,
            ct.a_count AS ta, ct.ab_count AS tab, ct.b_count AS tb, ct.bc_count AS tbc,
            ct.c_count AS tc, ct.d_count AS td, ct.f_count AS tf,
            ct.pdf_page_start
     FROM mv_course_terms ct
     JOIN mv_course mc ON mc.course_id = ct.course_id
     JOIN courses c ON c.course_id = ct.course_id
     WHERE (mc.a_count+mc.ab_count+mc.b_count+mc.bc_count+mc.c_count+mc.d_count+mc.f_count) = 0
       AND (mc.s_count+mc.u_count+mc.cr_count+mc.n_count+mc.p_count) > 0
       AND (ct.s_count+ct.u_count+ct.cr_count+ct.n_count+ct.p_count) > 0
     ORDER BY c.code, ct.term_code DESC
     LIMIT ?",
];

/// Selects a surgical set of diverse canary course-terms directly from
/// `course-db.sqlite` (legacy, mid, recent, large lecture, and redacted/no-GPA).
pub async fn select_site_canaries(
    db_path: &Path,
    limit: usize,
) -> Result<Vec<SqliteCourseCanary>, SqliteCensusError> {
    let url = format!("sqlite://{}?mode=ro", db_path.display());
    let mut conn = SqliteConnection::connect(&url).await?;
    let per_bucket = i64::try_from((limit / 4).max(1)).unwrap_or(4);

    let mut out = Vec::new();
    for sql in CANARY_QUERIES {
        let rows = sqlx::query(sql)
            .bind(per_bucket)
            .fetch_all(&mut conn)
            .await?;
        for row in &rows {
            out.push(canary_from_row(row)?);
        }
    }
    conn.close().await?;
    Ok(out)
}

macro_rules! letter_sums {
    () => {
        "sum(a_count) AS a, sum(ab_count) AS ab, sum(b_count) AS b, sum(bc_count) AS bc, \
         sum(c_count) AS c, sum(d_count) AS d, sum(f_count) AS f"
    };
}

/// Instructor, subject and semester headline queries: path, label, term
/// code and A to F sums, with a `LIMIT ?`.
const ENTITY_CANARY_QUERIES: [&str; 3] = [
    concat!(
        "SELECT '/instructors/' || i.code AS path, i.name AS label, 0 AS term_code, ",
        letter_sums!(),
        " FROM mv_instructor_terms t JOIN instructors i USING (instructor_id)
         GROUP BY i.instructor_id
         HAVING sum(a_count + ab_count + b_count + bc_count + c_count + d_count + f_count) >= 200
         ORDER BY substr(i.code, 2) LIMIT ?"
    ),
    concat!(
        "SELECT '/subjects/' || s.subject_code AS path, s.name AS label, 0 AS term_code, ",
        letter_sums!(),
        " FROM mv_subject_terms t JOIN subjects s USING (subject_code)
         GROUP BY s.subject_code
         HAVING sum(a_count + ab_count + b_count + bc_count + c_count + d_count + f_count) >= 200
         ORDER BY s.subject_code DESC LIMIT ?"
    ),
    concat!(
        "SELECT '/terms/' || term_code AS path, 'term ' || term_code AS label, term_code, ",
        letter_sums!(),
        " FROM mv_subject_terms
         GROUP BY term_code
         HAVING sum(a_count + ab_count + b_count + bc_count + c_count + d_count + f_count) > 0
         ORDER BY term_code DESC LIMIT ?"
    ),
];

/// Instructor, subject and semester pages to check, with their all-time
/// headline GPA: `per_kind` of each, spread across the alphabet or terms.
pub async fn select_entity_canaries(
    db_path: &Path,
    per_kind: usize,
) -> Result<Vec<ExpectedEntityCanary>, SqliteCensusError> {
    let url = format!("sqlite://{}?mode=ro", db_path.display());
    let mut conn = SqliteConnection::connect(&url).await?;
    let limit = i64::try_from(per_kind.max(1)).unwrap_or(4);
    let mut out = Vec::new();
    for sql in ENTITY_CANARY_QUERIES {
        for row in sqlx::query(sql).bind(limit).fetch_all(&mut conn).await? {
            let gpa = gpa_from_counts([
                row.try_get("a")?,
                row.try_get("ab")?,
                row.try_get("b")?,
                row.try_get("bc")?,
                row.try_get("c")?,
                row.try_get("d")?,
                row.try_get("f")?,
            ]);
            let Some(expected_gpa) = gpa else { continue };
            out.push(ExpectedEntityCanary {
                label: row.try_get("label")?,
                path: row.try_get("path")?,
                term_code: u16::try_from(row.try_get::<i64, _>("term_code")?).unwrap_or(0),
                expected_gpa,
            });
        }
    }
    conn.close().await?;
    Ok(out)
}
