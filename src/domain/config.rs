//! Parses `audit.textproto` via `prost-reflect` once at the boundary into
//! validated domain configuration types.

use std::sync::LazyLock;

use prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor};
use thiserror::Error;

use crate::{
    domain::types::{SampleSize, Season, Share, Tolerance, TypeError},
    proto::{DESCRIPTOR_SET, madgrades::verifier::v1 as wire},
};

static DESCRIPTOR_POOL: LazyLock<Result<DescriptorPool, String>> = LazyLock::new(|| {
    DescriptorPool::decode(DESCRIPTOR_SET).map_err(|err| format!("decode descriptor pool: {err}"))
});

/// Errors encountered while loading or validating an `AuditConfig` textproto.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("descriptor pool initialization failed: {0}")]
    DescriptorPool(String),
    #[error("textproto parse error: {0}")]
    Textproto(String),
    #[error("protobuf decode error: {0}")]
    ProtoDecode(#[from] prost::DecodeError),
    #[error("unsupported schema_version {0}; expected 1")]
    UnsupportedSchemaVersion(u32),
    #[error("release gate '{0}' is missing a rule variant")]
    MissingGateRule(String),
    #[error("stratum '{0}' is missing a selector variant")]
    MissingStratumSelector(String),
    #[error("field '{0}' has unspecified enum value")]
    UnspecifiedEnum(&'static str),
    #[error("invalid year range {first}..={last} in stratum '{name}'")]
    InvalidYearRange { name: String, first: u16, last: u16 },
    #[error("invalid class size range {min}..={max} in stratum '{name}'")]
    InvalidClassSizeRange { name: String, min: u32, max: u32 },
    #[error("visual dual coder enabled mode requires non-empty provider, model, and max_pages > 0")]
    InvalidVisualDualCoder,
    #[error(transparent)]
    Type(#[from] TypeError),
}

/// Entity kind for rollup strata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityKind {
    Course,
    Subject,
    Instructor,
}

/// Validated release gate rule.
#[derive(Clone, Debug, PartialEq)]
pub enum ReleaseGateRule {
    GpaRounding {
        max_abs_diff: Tolerance,
        max_outlier_rate: Share,
        scale_by_section_size: bool,
        exclude_academic_groups: Vec<String>,
    },
    TermVolumeDrift {
        season: Season,
        max_pct_drop: Tolerance,
        max_pct_spike: Tolerance,
    },
    SubjectCoverage {
        season: Season,
        min_subjects: u32,
    },
    CampusGpaDrift {
        season: Season,
        max_abs_delta: Tolerance,
    },
    CountSumIntegrity {
        allow_redacted_zero: bool,
        max_abs_count_diff: u32,
        max_outlier_rate: Share,
        exclude_academic_groups: Vec<String>,
    },
}

/// Named release gate from `audit.textproto`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseGateConfig {
    pub name: String,
    pub rule: ReleaseGateRule,
}

/// Validated stratified sampling selector.
#[derive(Clone, Debug, PartialEq)]
pub enum StratumSelector {
    TermEra { first_year: u16, last_year: u16 },
    NonLetterHeavy { min_non_letter_share: Share },
    RedactedSmallSection,
    ClassSizeBand { min_grades: u32, max_grades: u32 },
    EntityKind(EntityKind),
}

/// Named stratified sampling specification.
#[derive(Clone, Debug, PartialEq)]
pub struct StratumConfig {
    pub name: String,
    pub sample_size: SampleSize,
    pub selector: StratumSelector,
}

/// Validated visual dual-coder configuration (never enabled with missing fields).
#[derive(Clone, Debug, PartialEq)]
pub enum VisualDualCoderConfig {
    Disabled,
    Enabled {
        provider: String,
        model: String,
        max_pages: SampleSize,
        gpa_tolerance: Tolerance,
    },
}

/// Complete validated verifier configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditConfig {
    pub seed: u64,
    pub release_gates: Vec<ReleaseGateConfig>,
    pub strata: Vec<StratumConfig>,
    pub visual_dual_coder: VisualDualCoderConfig,
}

fn config_descriptor() -> Result<MessageDescriptor, ConfigError> {
    let pool = DESCRIPTOR_POOL
        .as_ref()
        .map_err(|err| ConfigError::DescriptorPool(err.clone()))?;
    pool.get_message_by_name("madgrades.verifier.v1.AuditConfig")
        .ok_or_else(|| ConfigError::DescriptorPool("AuditConfig message missing".to_owned()))
}

fn parse_season(raw: i32) -> Result<Season, ConfigError> {
    match wire::Season::try_from(raw) {
        Ok(wire::Season::Fall) => Ok(Season::Fall),
        Ok(wire::Season::Spring) => Ok(Season::Spring),
        Ok(wire::Season::Summer) => Ok(Season::Summer),
        _ => Err(ConfigError::UnspecifiedEnum("season")),
    }
}

fn parse_entity_kind(raw: i32) -> Result<EntityKind, ConfigError> {
    match wire::EntityKind::try_from(raw) {
        Ok(wire::EntityKind::Course) => Ok(EntityKind::Course),
        Ok(wire::EntityKind::Subject) => Ok(EntityKind::Subject),
        Ok(wire::EntityKind::Instructor) => Ok(EntityKind::Instructor),
        _ => Err(ConfigError::UnspecifiedEnum("entity_kind")),
    }
}

/// Parses and validates a textproto `AuditConfig` document.
pub fn parse_textproto(input: &str) -> Result<AuditConfig, ConfigError> {
    let descriptor = config_descriptor()?;
    let dynamic = DynamicMessage::parse_text_format(descriptor, input)
        .map_err(|err| ConfigError::Textproto(err.to_string()))?;
    let bytes = dynamic.encode_to_vec();
    let raw = wire::AuditConfig::decode(bytes.as_slice())?;
    validate_wire(raw)
}

fn validate_wire(raw: wire::AuditConfig) -> Result<AuditConfig, ConfigError> {
    if raw.schema_version != 1 {
        return Err(ConfigError::UnsupportedSchemaVersion(raw.schema_version));
    }
    let release_gates = raw
        .release_gates
        .into_iter()
        .map(validate_gate)
        .collect::<Result<Vec<_>, _>>()?;
    let strata = raw
        .strata
        .into_iter()
        .map(validate_stratum)
        .collect::<Result<Vec<_>, _>>()?;
    let visual_dual_coder = validate_visual_dual_coder(raw.visual_dual_coder)?;

    Ok(AuditConfig {
        seed: raw.seed,
        release_gates,
        strata,
        visual_dual_coder,
    })
}

fn validate_gate(gate: wire::ReleaseGate) -> Result<ReleaseGateConfig, ConfigError> {
    let name = non_empty(gate.name, "release_gate.name")?;
    let rule = match gate.rule {
        Some(wire::release_gate::Rule::GpaRounding(g)) => ReleaseGateRule::GpaRounding {
            max_abs_diff: Tolerance::new(g.max_abs_diff)?,
            max_outlier_rate: Share::new(g.max_outlier_rate)?,
            scale_by_section_size: g.scale_by_section_size,
            exclude_academic_groups: g.exclude_academic_groups,
        },
        Some(wire::release_gate::Rule::TermVolumeDrift(g)) => ReleaseGateRule::TermVolumeDrift {
            season: parse_season(g.season)?,
            max_pct_drop: Tolerance::new(g.max_pct_drop)?,
            max_pct_spike: Tolerance::new(g.max_pct_spike)?,
        },
        Some(wire::release_gate::Rule::SubjectCoverage(g)) => ReleaseGateRule::SubjectCoverage {
            season: parse_season(g.season)?,
            min_subjects: g.min_subjects,
        },
        Some(wire::release_gate::Rule::CampusGpaDrift(g)) => ReleaseGateRule::CampusGpaDrift {
            season: parse_season(g.season)?,
            max_abs_delta: Tolerance::new(g.max_abs_delta)?,
        },
        Some(wire::release_gate::Rule::CountSumIntegrity(g)) => {
            ReleaseGateRule::CountSumIntegrity {
                allow_redacted_zero: g.allow_redacted_zero,
                max_abs_count_diff: g.max_abs_count_diff,
                max_outlier_rate: Share::new(g.max_outlier_rate)?,
                exclude_academic_groups: g.exclude_academic_groups,
            }
        }
        None => return Err(ConfigError::MissingGateRule(name)),
    };
    Ok(ReleaseGateConfig { name, rule })
}

fn validate_stratum(stratum: wire::StratumSpec) -> Result<StratumConfig, ConfigError> {
    let name = non_empty(stratum.name, "stratum.name")?;
    let sample_size = SampleSize::new(stratum.sample_size)?;
    let selector = match stratum.selector {
        Some(wire::stratum_spec::Selector::TermEra(s)) => {
            let first_year =
                u16::try_from(s.first_year).map_err(|_| ConfigError::InvalidYearRange {
                    name: name.clone(),
                    first: u16::MAX,
                    last: 0,
                })?;
            let last_year =
                u16::try_from(s.last_year).map_err(|_| ConfigError::InvalidYearRange {
                    name: name.clone(),
                    first: first_year,
                    last: 0,
                })?;
            if first_year > last_year {
                return Err(ConfigError::InvalidYearRange {
                    name,
                    first: first_year,
                    last: last_year,
                });
            }
            StratumSelector::TermEra {
                first_year,
                last_year,
            }
        }
        Some(wire::stratum_spec::Selector::NonLetterHeavy(s)) => StratumSelector::NonLetterHeavy {
            min_non_letter_share: Share::new(s.min_non_letter_share)?,
        },
        Some(wire::stratum_spec::Selector::Redacted(_)) => StratumSelector::RedactedSmallSection,
        Some(wire::stratum_spec::Selector::ClassSize(s)) => {
            if s.min_grades > s.max_grades {
                return Err(ConfigError::InvalidClassSizeRange {
                    name,
                    min: s.min_grades,
                    max: s.max_grades,
                });
            }
            StratumSelector::ClassSizeBand {
                min_grades: s.min_grades,
                max_grades: s.max_grades,
            }
        }
        Some(wire::stratum_spec::Selector::EntityKind(s)) => {
            StratumSelector::EntityKind(parse_entity_kind(s.kind)?)
        }
        None => return Err(ConfigError::MissingStratumSelector(name)),
    };
    Ok(StratumConfig {
        name,
        sample_size,
        selector,
    })
}

fn validate_visual_dual_coder(
    raw: Option<wire::VisualDualCoder>,
) -> Result<VisualDualCoderConfig, ConfigError> {
    match raw.and_then(|v| v.mode) {
        None | Some(wire::visual_dual_coder::Mode::Disabled(_)) => {
            Ok(VisualDualCoderConfig::Disabled)
        }
        Some(wire::visual_dual_coder::Mode::Enabled(e)) => {
            if e.provider.trim().is_empty() || e.model.trim().is_empty() {
                return Err(ConfigError::InvalidVisualDualCoder);
            }
            let max_pages =
                SampleSize::new(e.max_pages).map_err(|_| ConfigError::InvalidVisualDualCoder)?;
            Ok(VisualDualCoderConfig::Enabled {
                provider: e.provider,
                model: e.model,
                max_pages,
                gpa_tolerance: Tolerance::new(e.gpa_tolerance)?,
            })
        }
    }
}

fn non_empty(value: String, field: &'static str) -> Result<String, ConfigError> {
    if value.trim().is_empty() {
        Err(ConfigError::Type(TypeError::EmptyIdentifier(field)))
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    #[gtest]
    fn parses_default_verify_textproto() {
        let raw = include_str!("../../verify.textproto");
        let cfg = parse_textproto(raw).unwrap();
        expect_that!(cfg.seed, eq(20_261_210));
        expect_that!(cfg.release_gates.len(), eq(8));
        expect_that!(cfg.strata.len(), eq(3));
        expect_that!(cfg.visual_dual_coder, eq(&VisualDualCoderConfig::Disabled));
    }

    #[gtest]
    fn rejects_invalid_states_at_parse_boundary() {
        let bad_version = "schema_version: 2";
        expect_that!(parse_textproto(bad_version), err(anything()));

        let unknown_field = "schema_version: 1\nmade_up_field: 42";
        expect_that!(parse_textproto(unknown_field), err(anything()));

        let inverted_years = r#"
            schema_version: 1
            strata { name: "bad" sample_size: 5 term_era { first_year: 2025 last_year: 2020 } }
        "#;
        expect_that!(parse_textproto(inverted_years), err(anything()));

        let zero_sample = r#"
            schema_version: 1
            strata { name: "zero" sample_size: 0 redacted {} }
        "#;
        expect_that!(parse_textproto(zero_sample), err(anything()));
    }
}
