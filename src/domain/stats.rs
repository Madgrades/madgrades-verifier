//! Pure statistical helpers: per-stratum 95% Wilson score confidence intervals
//! and boundary-safe population-weighted stratified accuracy lower bounds.

use serde::{Deserialize, Serialize};

/// 95% Wilson score confidence interval for an observed match proportion within
/// one simple random sample (e.g. a single mutually exclusive stratum).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WilsonInterval {
    pub successes: u64,
    pub trials: u64,
    pub point_estimate: f64,
    pub lower_95: f64,
    pub upper_95: f64,
}

impl WilsonInterval {
    /// Computes the two-sided 95% Wilson score interval (`z = 1.959963984540054`).
    /// Returns `None` when `trials == 0` or `successes > trials`.
    #[expect(
        clippy::cast_precision_loss,
        reason = "audit trial counts are far below 2^53"
    )]
    pub fn compute(successes: u64, trials: u64) -> Option<Self> {
        if trials == 0 || successes > trials {
            return None;
        }
        let z = 1.959_963_984_540_054_f64;
        let z2 = z * z;
        let n = trials as f64;
        let p = (successes as f64) / n;
        let denom = 1.0 + z2 / n;
        let center = (p + z2 / (2.0 * n)) / denom;
        let margin = (z / denom) * ((p * (1.0 - p) / n) + (z2 / (4.0 * n * n))).sqrt();
        Some(Self {
            successes,
            trials,
            point_estimate: p,
            lower_95: (center - margin).clamp(0.0, 1.0),
            upper_95: (center + margin).clamp(0.0, 1.0),
        })
    }
}

/// One mutually exclusive stratum's audited outcomes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StratumAuditResult {
    pub name: String,
    pub population_size: u64,
    pub sampled_size: u64,
    pub exact_matches: u64,
    pub needs_human_review: u64,
    pub wilson_95: Option<WilsonInterval>,
}

/// Population-weighted stratified accuracy estimate across MECE strata with a
/// boundary-safe 95% lower confidence bound (never collapses to `0.00% SE`
/// when 0 errors are observed).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StratifiedEstimate {
    pub total_population: u64,
    pub total_sampled: u64,
    pub weighted_point_estimate: f64,
    /// Boundary-safe 95% lower confidence bound on population accuracy.
    pub lower_95: f64,
}

impl StratifiedEstimate {
    /// Computes the stratified estimate across `strata`.
    ///
    /// Returns `None` if `total_population == 0`, `total_sampled == 0`, or any
    /// non-empty stratum has `sampled_size == 0` (incomplete stratified frame).
    #[expect(
        clippy::cast_precision_loss,
        reason = "population and sample counts are far below 2^53"
    )]
    pub fn compute(strata: &[StratumAuditResult]) -> Option<Self> {
        let total_pop: u64 = strata.iter().map(|s| s.population_size).sum();
        let total_sampled: u64 = strata.iter().map(|s| s.sampled_size).sum();
        if total_pop == 0 || total_sampled == 0 {
            return None;
        }
        // Refuse to produce a misleading population estimate if any non-empty
        // stratum was left unsampled (e.g., due to max_pages exhaustion).
        if strata
            .iter()
            .any(|s| s.population_size > 0 && s.sampled_size == 0)
        {
            return None;
        }
        let n_pop = total_pop as f64;
        let mut p_hat = 0.0_f64;
        let mut weighted_wilson_lower = 0.0_f64;
        let mut max_w_over_n = 0.0_f64;
        let mut total_errors = 0_u64;

        for s in strata {
            if s.population_size == 0 {
                continue;
            }
            let w_h = (s.population_size as f64) / n_pop;
            let p_h = (s.exact_matches as f64) / (s.sampled_size as f64);
            p_hat += w_h * p_h;
            total_errors += s.sampled_size.saturating_sub(s.exact_matches);
            let ratio = w_h / (s.sampled_size as f64);
            if ratio > max_w_over_n {
                max_w_over_n = ratio;
            }
            if let Some(w) = s.wilson_95 {
                weighted_wilson_lower += w_h * w.lower_95;
            }
        }

        // At 0 total errors, the exact frequentist 95% upper bound on population
        // error rate is -ln(0.05) * max_h(w_h / n_h) (generalized rule of 3).
        // For k > 0 errors, use the conservative weighted sum of per-stratum
        // 95% Wilson lower bounds.
        let lower_95 = if total_errors == 0 {
            let e_upper = 2.995_732_273_553_991_f64 * max_w_over_n;
            (1.0 - e_upper).clamp(0.0, 1.0)
        } else {
            weighted_wilson_lower.clamp(0.0, p_hat)
        };

        Some(Self {
            total_population: total_pop,
            total_sampled,
            weighted_point_estimate: p_hat.clamp(0.0, 1.0),
            lower_95,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn wilson_interval_brackets_point_estimate_inside_unit_interval(
            trials in 1u64..100_000,
            frac in 0.0f64..=1.0,
        ) {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "bounded test generator")]
            let successes = ((trials as f64) * frac).round() as u64;
            let successes = successes.min(trials);
            let ci = WilsonInterval::compute(successes, trials).unwrap();
            prop_assert!(ci.lower_95 >= 0.0);
            prop_assert!(ci.lower_95 <= ci.point_estimate + 1e-12);
            prop_assert!(ci.point_estimate <= ci.upper_95 + 1e-12);
            prop_assert!(ci.upper_95 <= 1.0);
        }
    }

    #[test]
    fn stratified_estimator_weights_by_stratum_population() {
        let strata = vec![
            StratumAuditResult {
                name: "small".to_owned(),
                population_size: 100,
                sampled_size: 50,
                exact_matches: 25,
                needs_human_review: 0,
                wilson_95: WilsonInterval::compute(25, 50),
            },
            StratumAuditResult {
                name: "large".to_owned(),
                population_size: 900,
                sampled_size: 50,
                exact_matches: 50,
                needs_human_review: 0,
                wilson_95: WilsonInterval::compute(50, 50),
            },
        ];
        let est = StratifiedEstimate::compute(&strata).unwrap();
        assert!((est.weighted_point_estimate - 0.95).abs() < 1e-9);
        assert!(est.lower_95 > 0.85 && est.lower_95 < 0.95);
    }

    #[test]
    fn zero_error_stratified_lcb_never_collapses_to_100_percent() {
        let strata = vec![
            StratumAuditResult {
                name: "era1".to_owned(),
                population_size: 100_000,
                sampled_size: 60,
                exact_matches: 60,
                needs_human_review: 0,
                wilson_95: WilsonInterval::compute(60, 60),
            },
            StratumAuditResult {
                name: "era2".to_owned(),
                population_size: 100_000,
                sampled_size: 60,
                exact_matches: 60,
                needs_human_review: 0,
                wilson_95: WilsonInterval::compute(60, 60),
            },
            StratumAuditResult {
                name: "era3".to_owned(),
                population_size: 100_000,
                sampled_size: 60,
                exact_matches: 60,
                needs_human_review: 0,
                wilson_95: WilsonInterval::compute(60, 60),
            },
        ];
        let est = StratifiedEstimate::compute(&strata).unwrap();
        assert!((est.weighted_point_estimate - 1.0).abs() < 1e-12);
        // 1 - 2.9957 * (1/3 / 60) ~= 0.98336
        assert!(est.lower_95 > 0.98 && est.lower_95 < 0.99);
    }

    #[test]
    fn returns_none_when_any_non_empty_stratum_is_unsampled() {
        let strata = vec![
            StratumAuditResult {
                name: "era1".to_owned(),
                population_size: 100,
                sampled_size: 20,
                exact_matches: 20,
                needs_human_review: 0,
                wilson_95: WilsonInterval::compute(20, 20),
            },
            StratumAuditResult {
                name: "era2".to_owned(),
                population_size: 100,
                sampled_size: 0,
                exact_matches: 0,
                needs_human_review: 0,
                wilson_95: None,
            },
        ];
        assert!(StratifiedEstimate::compute(&strata).is_none());
    }
}
