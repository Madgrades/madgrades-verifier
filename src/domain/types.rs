//! Validated domain types where invalid states are unrepresentable.

use std::{fmt, num::NonZeroU32};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Error returned when a raw value fails domain boundary validation.
#[derive(Debug, Error, PartialEq)]
pub enum TypeError {
    #[error(
        "invalid UW-Madison term code {0}: last digit must be 2 (Fall), 4 (Spring), or 6 (Summer)"
    )]
    InvalidTermCode(u16),
    #[error("GPA {0} is out of UW-Madison's 0.0 to 4.0 range")]
    InvalidGpa(f64),
    #[error("share {0} must be within 0.0 to 1.0")]
    InvalidShare(f64),
    #[error("tolerance {0} must be finite and non-negative")]
    InvalidTolerance(f64),
    #[error("sample size must be at least 1")]
    ZeroSampleSize,
    #[error("PDF page number must be at least 1")]
    ZeroPdfPage,
    #[error("empty identifier for {0}")]
    EmptyIdentifier(&'static str),
}

/// Academic season encoded in UW-Madison's 4-digit term codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Season {
    Fall,
    Spring,
    Summer,
}

impl fmt::Display for Season {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fall => f.write_str("Fall"),
            Self::Spring => f.write_str("Spring"),
            Self::Summer => f.write_str("Summer"),
        }
    }
}

/// Validated UW-Madison term code (e.g., 1264 = Spring 2026, 972 = Fall 1996).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TermCode(u16);

impl TermCode {
    pub fn parse(raw: u16) -> Result<Self, TypeError> {
        match raw % 10 {
            2 | 4 | 6 if raw >= 900 => Ok(Self(raw)),
            _ => Err(TypeError::InvalidTermCode(raw)),
        }
    }

    pub const fn raw(self) -> u16 {
        self.0
    }

    pub const fn season(self) -> Season {
        match self.0 % 10 {
            2 => Season::Fall,
            4 => Season::Spring,
            _ => Season::Summer,
        }
    }

    /// Calendar year of the term (e.g., 1262 -> 2025, 1264 -> 2026, 972 -> 1996).
    pub const fn calendar_year(self) -> u16 {
        let academic_end_year = 1900 + (self.0 / 10);
        match self.season() {
            Season::Fall => academic_end_year.saturating_sub(1),
            Season::Spring | Season::Summer => academic_end_year,
        }
    }
}

impl fmt::Display for TermCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} ({})", self.season(), self.calendar_year(), self.0)
    }
}

/// Non-zero sample size for stratified sampling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SampleSize(NonZeroU32);

impl SampleSize {
    pub fn new(raw: u32) -> Result<Self, TypeError> {
        NonZeroU32::new(raw)
            .map(Self)
            .ok_or(TypeError::ZeroSampleSize)
    }

    pub const fn get(self) -> usize {
        self.0.get() as usize
    }
}

/// Validated GPA on UW-Madison's 0.0 to 4.0 scale.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Gpa(f64);

impl Gpa {
    pub fn new(raw: f64) -> Result<Self, TypeError> {
        if raw.is_finite() && (0.0..=4.0).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(TypeError::InvalidGpa(raw))
        }
    }

    pub const fn get(self) -> f64 {
        self.0
    }
}

/// Validated proportion in `[0.0, 1.0]`.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Share(f64);

impl Share {
    pub fn new(raw: f64) -> Result<Self, TypeError> {
        if raw.is_finite() && (0.0..=1.0).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(TypeError::InvalidShare(raw))
        }
    }

    pub const fn get(self) -> f64 {
        self.0
    }
}

/// Finite, non-negative numeric tolerance.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Tolerance(f64);

impl Tolerance {
    /// Exact 2-decimal display GPA rounding tolerance (`0.0055`).
    pub const DEFAULT_DISPLAY_GPA: Self = Self(0.0055);

    pub fn new(raw: f64) -> Result<Self, TypeError> {
        if raw.is_finite() && raw >= 0.0 {
            Ok(Self(raw))
        } else {
            Err(TypeError::InvalidTolerance(raw))
        }
    }

    pub const fn get(self) -> f64 {
        self.0
    }
}

/// 1-indexed Registrar PDF page number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PdfPage(NonZeroU32);

impl PdfPage {
    pub fn new(raw: u32) -> Result<Self, TypeError> {
        NonZeroU32::new(raw).map(Self).ok_or(TypeError::ZeroPdfPage)
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// A-F letter grade counts on UW-Madison's 7-tier scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LetterCounts {
    pub a: u32,
    pub ab: u32,
    pub b: u32,
    pub bc: u32,
    pub c: u32,
    pub d: u32,
    pub f: u32,
}

impl LetterCounts {
    pub const fn total(self) -> u32 {
        self.a + self.ab + self.b + self.bc + self.c + self.d + self.f
    }

    /// Weighted GPA on UW-Madison's scale (A=4.0, AB=3.5, B=3.0, BC=2.5, C=2.0, D=1.0, F=0.0).
    pub fn weighted_gpa(self) -> Option<Gpa> {
        let total = self.total();
        if total == 0 {
            return None;
        }
        let points = f64::from(self.a) * 4.0
            + f64::from(self.ab) * 3.5
            + f64::from(self.b) * 3.0
            + f64::from(self.bc) * 2.5
            + f64::from(self.c) * 2.0
            + f64::from(self.d) * 1.0;
        Gpa::new(points / f64::from(total)).ok()
    }
}

/// Non-letter grade counts reported by the UW-Madison Registrar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NonLetterCounts {
    pub s: u32,
    pub u: u32,
    pub cr: u32,
    pub n: u32,
    pub p: u32,
    pub i: u32,
    pub nw: u32,
    pub nr: u32,
    pub other: u32,
}

impl NonLetterCounts {
    pub const fn total(self) -> u32 {
        self.s + self.u + self.cr + self.n + self.p + self.i + self.nw + self.nr + self.other
    }
}

/// Reporting state of a section in the Registrar grade distribution CSV.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SectionReporting {
    /// Section has fewer than 5 students and is FERPA-redacted (`***`) by the Registrar.
    Redacted,
    /// Section has reported counts and an optional Registrar-printed average GPA.
    Reported {
        reported_gpa: Option<Gpa>,
        letters: LetterCounts,
        non_letters: NonLetterCounts,
    },
}

/// One parsed section row from `madgrades-course-data/clean/grades/<term>.csv`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SectionRecord {
    pub term_code: TermCode,
    pub academic_group_code: String,
    pub subject_code: String,
    pub subject_abbreviation: String,
    pub course_number: String,
    pub course_name: String,
    pub section: String,
    pub section_extra: String,
    pub num_grades: u32,
    pub reporting: SectionReporting,
    pub pdf_page: Option<PdfPage>,
    pub source_ref: String,
}

impl SectionRecord {
    /// Fraction of grades that are non-letter marks, or 0.0 when redacted/empty.
    pub fn non_letter_share(&self) -> f64 {
        match self.reporting {
            SectionReporting::Redacted => 0.0,
            SectionReporting::Reported {
                letters,
                non_letters,
                ..
            } => {
                let total = letters.total() + non_letters.total();
                if total == 0 {
                    0.0
                } else {
                    f64::from(non_letters.total()) / f64::from(total)
                }
            }
        }
    }

    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.term_code.raw(),
            self.subject_code,
            self.course_number,
            self.section
        )
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;
    use proptest::prelude::*;

    use super::*;

    #[gtest]
    fn term_code_decodes_season_and_year() {
        let fall96 = TermCode::parse(972).unwrap();
        expect_that!(fall96.season(), eq(Season::Fall));
        expect_that!(fall96.calendar_year(), eq(1996));

        let spring26 = TermCode::parse(1264).unwrap();
        expect_that!(spring26.season(), eq(Season::Spring));
        expect_that!(spring26.calendar_year(), eq(2026));

        let summer26 = TermCode::parse(1266).unwrap();
        expect_that!(summer26.season(), eq(Season::Summer));
        expect_that!(summer26.calendar_year(), eq(2026));

        expect_that!(TermCode::parse(1263), err(anything()));
        expect_that!(TermCode::parse(12), err(anything()));
    }

    proptest! {
        #[test]
        fn weighted_gpa_is_always_in_valid_bounds(
            a in 0u32..500,
            ab in 0u32..500,
            b in 0u32..500,
            bc in 0u32..500,
            c in 0u32..500,
            d in 0u32..500,
            f in 0u32..500,
        ) {
            let counts = LetterCounts { a, ab, b, bc, c, d, f };
            if counts.total() == 0 {
                prop_assert!(counts.weighted_gpa().is_none());
            } else {
                let gpa = counts.weighted_gpa().unwrap().get();
                prop_assert!((0.0..=4.0).contains(&gpa));
            }
        }
    }
}
