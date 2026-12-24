use std::fs;

use googletest::prelude::*;
use madgrades_verifier::{
    domain::{
        config::parse_textproto,
        parity::{Finding, VisualReadOutcome},
        report::Stage,
        types::{Gpa, PdfPage, TermCode},
    },
    runner::{RunOptions, VisualAudit, run_audit},
    sources::visual::FixtureVisualDualCoder,
};
use tempfile::tempdir;

const HEADER: &str = "term_code,academic_group_code,subject_code,subject_abbreviation,subject_short_description,course_number,course_name,section,section_extra,num_grades,redacted,ave_gpa,a_pct,a_count,ab_pct,ab_count,b_pct,b_count,bc_pct,bc_count,c_pct,c_count,d_pct,d_count,f_pct,f_count,s_pct,s_count,u_pct,u_count,cr_pct,cr_count,n_pct,n_count,p_pct,p_count,i_pct,i_count,nw_pct,nw_count,nr_pct,nr_count,other_pct,other_count,source\n";

#[gtest]
#[tokio::test]
async fn end_to_end_gates_mece_strata_and_visual_dual_coder() {
    let dir = tempdir().unwrap();
    let csv_1264 = format!(
        "{HEADER}\
1264,L&S,266,COMP SCI,COMPUTER SCIENCES,252,Intro to Computer Engineering,001,,20,false,3.500,50.0,10,0,0,50.0,10,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1264-PDGR.csv:2 (page 12)\n\
1264,L&S,266,COMP SCI,COMPUTER SCIENCES,699,Directed Study,001,,4,true,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,,1264-PDGR.csv:3 (page 13)\n"
    );
    fs::write(dir.path().join("1264.csv"), csv_1264).unwrap();

    let cfg = parse_textproto(
        r#"
        schema_version: 1
        seed: 7
        release_gates {
          name: "count_sum_integrity"
          count_sum_integrity { allow_redacted_zero: true }
        }
        release_gates {
          name: "registrar_gpa_rounding"
          gpa_rounding { max_abs_diff: 0.005 }
        }
        strata {
          name: "era_2016_2026"
          sample_size: 5
          term_era { first_year: 2016 last_year: 2026 }
        }
        "#,
    )
    .unwrap();

    // Replay a blind visual disagreement on COMP SCI 252 section 001 (page 12).
    let mut visual = FixtureVisualDualCoder::default();
    visual.insert(
        TermCode::parse(1264).unwrap(),
        PdfPage::new(12).unwrap(),
        "COMP SCI 252",
        "001",
        VisualReadOutcome::Read {
            pdf_page: PdfPage::new(12).unwrap(),
            visual_gpa: Some(Gpa::new(3.10).unwrap()),
            visual_total_grades: Some(20),
        },
    );

    let report = run_audit(
        &cfg,
        &RunOptions {
            grades_dir: Some(dir.path()),
            sqlite_db: None,
            pdf_dir: None,
            site_url: None,
            site_cookie: None,
            canary_count: 0,
            target_term: None,
            visual: VisualAudit::Run(&visual),
        },
    )
    .await
    .unwrap();

    expect_that!(report.all_gates_passed(), eq(true));
    expect_that!(report.total_sections_scanned, eq(2));
    expect_that!(report.distinct_terms, eq(1));
    expect_that!(report.visual_findings.len(), eq(1));
    expect_that!(
        matches!(
            report.visual_findings[0],
            Finding::VisualDisagreement { .. }
        ),
        eq(true)
    );
    let md = report.to_markdown();
    expect_that!(md, contains_substring("| `csv_gates` | PASS |"));
    expect_that!(md, contains_substring("VisualDualCoder"));
    // The disagreement fails the audit stage, and so the run.
    expect_that!(report.passed(), eq(false));
    expect_that!(md, contains_substring("**Verdict: FAIL.**"));
    expect_that!(
        md,
        contains_substring("| `pdf_visual_audit` | FAIL | 1 sections disagree or need review |")
    );
}

#[gtest]
#[tokio::test]
async fn reports_stages_that_did_not_run_as_skipped_not_passed() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("1264.csv"),
        format!(
            "{HEADER}\
1264,L&S,266,COMP SCI,COMPUTER SCIENCES,252,Intro to Computer Engineering,001,,20,false,3.500,50.0,10,0,0,50.0,10,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1264-PDGR.csv:2 (page 12)\n"
        ),
    )
    .unwrap();
    let cfg = parse_textproto(
        r#"
        schema_version: 1
        seed: 7
        release_gates {
          name: "count_sum_integrity"
          count_sum_integrity { allow_redacted_zero: true }
        }
        visual_dual_coder { disabled {} }
        "#,
    )
    .unwrap();

    let report = run_audit(
        &cfg,
        &RunOptions {
            grades_dir: Some(dir.path()),
            sqlite_db: None,
            pdf_dir: None,
            site_url: None,
            site_cookie: None,
            canary_count: 16,
            target_term: None,
            visual: VisualAudit::Skipped("disabled in verify.textproto".to_owned()),
        },
    )
    .await
    .unwrap();

    // Nothing failed, so the run passes, but only the CSV gates count as
    // passed; the rest are listed as skipped, with why.
    expect_that!(report.passed(), eq(true));
    expect_that!(
        report.passed_stages().collect::<Vec<_>>(),
        eq(&vec![Stage::CsvGates])
    );
    expect_that!(
        report.skipped().collect::<Vec<_>>(),
        eq(&vec![
            (Stage::PdfGrandTotal, "no --pdf-dir"),
            (Stage::SqliteCensus, "no --sqlite-db"),
            (Stage::SiteCanaries, "no --sqlite-db"),
            (Stage::PdfVisualAudit, "disabled in verify.textproto"),
        ])
    );
    let md = report.to_markdown();
    expect_that!(
        md,
        contains_substring("| `pdf_visual_audit` | SKIPPED | disabled in verify.textproto |")
    );
    expect_that!(
        md,
        contains_substring("Skipped, so not counted as passed: `pdf_grand_total`")
    );
    // A stage the caller requires fails the run when it didn't pass.
    let mut required = report.clone();
    required.require(&[Stage::SqliteCensus]);
    expect_that!(required.passed, eq(false));
    expect_that!(
        required.to_markdown(),
        contains_substring("Required to pass: sqlite_census.")
    );

    let json = serde_json::to_value(&report).unwrap();
    expect_that!(json["passed"].as_bool(), some(eq(true)));
    expect_that!(
        json["stages"][4].to_string(),
        eq(
            r#"{"reason":"disabled in verify.textproto","stage":"pdf_visual_audit","status":"skipped"}"#
        )
    );
}

fn options(grades_dir: Option<&std::path::Path>) -> RunOptions<'_> {
    RunOptions {
        grades_dir,
        sqlite_db: None,
        pdf_dir: None,
        site_url: None,
        site_cookie: None,
        canary_count: 16,
        target_term: None,
        visual: VisualAudit::Skipped("disabled in verify.textproto".to_owned()),
    }
}

#[gtest]
#[tokio::test]
async fn a_run_that_checks_nothing_fails() {
    let cfg = parse_textproto("schema_version: 1\nseed: 7").unwrap();
    let report = run_audit(&cfg, &options(None)).await.unwrap();
    expect_that!(report.passed_stages().count(), eq(0));
    expect_that!(report.passed, eq(false));
    expect_that!(
        report.to_markdown(),
        contains_substring("**Verdict: FAIL.** Passed: none.")
    );
}

#[gtest]
#[tokio::test]
async fn an_empty_grades_dir_fails_the_csv_gates() {
    let dir = tempdir().unwrap();
    let cfg = parse_textproto(
        r#"
        schema_version: 1
        seed: 7
        release_gates {
          name: "count_sum_integrity"
          count_sum_integrity { allow_redacted_zero: true }
        }
        "#,
    )
    .unwrap();
    let report = run_audit(&cfg, &options(Some(dir.path()))).await.unwrap();
    expect_that!(report.passed, eq(false));
    expect_that!(
        report.to_markdown(),
        contains_substring("| `csv_gates` | FAIL | --grades-dir has no sections |")
    );
}

#[gtest]
#[tokio::test]
async fn a_pdf_dir_matching_no_term_fails_the_grand_total() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("1264.csv"),
        format!(
            "{HEADER}\
1264,L&S,266,COMP SCI,COMPUTER SCIENCES,252,Intro to Computer Engineering,001,,20,false,3.500,50.0,10,0,0,50.0,10,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1264-PDGR.csv:2 (page 12)\n"
        ),
    )
    .unwrap();
    let pdfs = tempdir().unwrap();
    let cfg = parse_textproto("schema_version: 1\nseed: 7").unwrap();
    let mut opts = options(Some(dir.path()));
    opts.pdf_dir = Some(pdfs.path());
    let report = run_audit(&cfg, &opts).await.unwrap();
    expect_that!(report.passed, eq(false));
    expect_that!(
        report.to_markdown(),
        contains_substring("| `pdf_grand_total` | FAIL | failed: pdf_grand_total_checksum |")
    );
}
