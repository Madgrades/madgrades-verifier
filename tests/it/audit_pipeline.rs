use std::fs;

use googletest::prelude::*;
use madgrades_verifier::{
    domain::{
        config::parse_textproto,
        parity::{Finding, VisualReadOutcome},
        types::{Gpa, PdfPage, TermCode},
    },
    runner::{RunOptions, run_audit},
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
            grades_dir: dir.path(),
            sqlite_db: None,
            pdf_dir: None,
            site_url: None,
            canary_count: 0,
            target_term: None,
            visual_coder: Some(&visual),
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
    expect_that!(md, contains_substring("ALL PASSED"));
    expect_that!(md, contains_substring("VisualDualCoder"));
}
