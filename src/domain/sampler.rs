//! Deterministic seeded stratified sampling over Registrar section records.

use serde::{Deserialize, Serialize};

use crate::domain::{
    config::{StratumConfig, StratumSelector},
    types::{SectionRecord, SectionReporting},
};

/// Sampled records for one declarative stratum.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StratumSample {
    pub stratum_name: String,
    pub population_size: usize,
    pub requested_size: usize,
    pub sampled: Vec<SectionRecord>,
}

/// Deterministic 64-bit SplitMix64 PRNG so repeated runs with the same seed
/// select identical strata without external RNG dependencies.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "bounded by slice length which fits in usize"
    )]
    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() % (bound as u64)) as usize
    }
}

fn matches_selector(record: &SectionRecord, selector: &StratumSelector) -> bool {
    match selector {
        StratumSelector::TermEra {
            first_year,
            last_year,
        } => {
            let year = record.term_code.calendar_year();
            year >= *first_year && year <= *last_year
        }
        StratumSelector::NonLetterHeavy {
            min_non_letter_share,
        } => record.non_letter_share() >= min_non_letter_share.get(),
        StratumSelector::RedactedSmallSection => {
            matches!(record.reporting, SectionReporting::Redacted)
        }
        StratumSelector::ClassSizeBand {
            min_grades,
            max_grades,
        } => record.num_grades >= *min_grades && record.num_grades <= *max_grades,
        StratumSelector::EntityKind(_) => true,
    }
}

/// Draws deterministic stratified samples for every configured stratum.
pub fn draw_stratified_samples(
    seed: u64,
    strata: &[StratumConfig],
    records: &[SectionRecord],
) -> Vec<StratumSample> {
    let mut rng = SplitMix64(seed);
    strata
        .iter()
        .map(|stratum| {
            let mut eligible: Vec<&SectionRecord> = records
                .iter()
                .filter(|rec| matches_selector(rec, &stratum.selector))
                .collect();
            // Sort by canonical key before shuffling so input file order never affects samples.
            eligible.sort_by_key(|a| a.key());
            let population_size = eligible.len();
            let take = stratum.sample_size.get().min(population_size);
            // Partial Fisher-Yates shuffle for `take` elements.
            for i in 0..take {
                let offset = rng.next_usize(population_size - i);
                eligible.swap(i, i + offset);
            }
            let sampled = eligible.into_iter().take(take).cloned().collect();
            StratumSample {
                stratum_name: stratum.name.clone(),
                population_size,
                requested_size: stratum.sample_size.get(),
                sampled,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;
    use proptest::prelude::*;

    use super::*;
    use crate::domain::types::{LetterCounts, NonLetterCounts, SampleSize, TermCode};

    fn rec(term: u16, num: u32, grades: u32) -> SectionRecord {
        SectionRecord {
            term_code: TermCode::parse(term).unwrap(),
            academic_group_code: "L&S".to_owned(),
            subject_code: "266".to_owned(),
            subject_abbreviation: "COMP SCI".to_owned(),
            course_number: num.to_string(),
            course_name: format!("Course {num}"),
            section: "001".to_owned(),
            section_extra: String::new(),
            num_grades: grades,
            reporting: SectionReporting::Reported {
                reported_gpa: None,
                letters: LetterCounts {
                    a: grades,
                    ..LetterCounts::default()
                },
                non_letters: NonLetterCounts::default(),
            },
            pdf_page: None,
            source_ref: "test.csv:1".to_owned(),
        }
    }

    #[gtest]
    fn sampling_is_deterministic_and_independent_of_input_order() {
        let a = vec![
            rec(1264, 200, 100),
            rec(1264, 300, 200),
            rec(1264, 400, 350),
        ];
        let mut b = a.clone();
        b.reverse();
        let strata = vec![StratumConfig {
            name: "recent".to_owned(),
            sample_size: SampleSize::new(2).unwrap(),
            selector: StratumSelector::TermEra {
                first_year: 2020,
                last_year: 2026,
            },
        }];
        let s1 = draw_stratified_samples(42, &strata, &a);
        let s2 = draw_stratified_samples(42, &strata, &b);
        expect_that!(s1, eq(&s2));
        expect_that!(s1[0].sampled.len(), eq(2));
    }

    proptest! {
        #[test]
        fn sampled_count_never_exceeds_population_or_request(
            seed in any::<u64>(),
            req in 1u32..25,
            pop in 0usize..20,
        ) {
            let records: Vec<SectionRecord> = (0..pop)
                .map(|i| rec(1264, 100 + u32::try_from(i).unwrap(), 50))
                .collect();
            let strata = vec![StratumConfig {
                name: "era".to_owned(),
                sample_size: SampleSize::new(req).unwrap(),
                selector: StratumSelector::TermEra { first_year: 2020, last_year: 2026 },
            }];
            let out = draw_stratified_samples(seed, &strata, &records);
            prop_assert_eq!(out[0].sampled.len(), (req as usize).min(pop));
        }
    }
}
