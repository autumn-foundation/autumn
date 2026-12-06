//! The `[resilience]` section and its environment overrides.

use serde::Deserialize;

use super::AutumnConfig;
use super::env::Env;
use super::env_overrides::parse_env_option;

/// Resilience policy configurations.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResilienceConfig {
    /// Circuit breaker configurations.
    #[serde(default)]
    pub circuit_breaker: CircuitBreakerConfig,
}

/// Circuit breaker configuration structure.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CircuitBreakerConfig {
    /// Default circuit breaker policies.
    #[serde(default)]
    pub defaults: CircuitBreakerPolicyConfig,
    /// Per-host circuit breaker policy overrides.
    #[serde(default)]
    pub hosts: std::collections::HashMap<String, CircuitBreakerPolicyConfig>,
}

/// Configurable settings for a circuit breaker policy.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CircuitBreakerPolicyConfig {
    /// Failure ratio threshold (e.g. 0.5) to trip the breaker.
    pub failure_ratio_threshold: Option<f64>,
    /// Sample window duration in seconds.
    pub sample_window_secs: Option<u64>,
    /// Minimum samples required to evaluate failure ratio.
    pub minimum_sample_count: Option<u64>,
    /// Open state duration in seconds before entering half-open.
    pub open_duration_secs: Option<u64>,
    /// Number of successful trials required in half-open state to close the breaker.
    pub half_open_trial_count: Option<u64>,
    /// A call of this many milliseconds or more is slow. `0` turns slow-call
    /// detection off.
    pub slow_call_duration_threshold_ms: Option<u64>,
    /// The breaker opens when the slow-call ratio is this value or more.
    /// Example: `0.8`.
    pub slow_call_rate_threshold: Option<f64>,
    /// What a call cancelled at or after the slow-call threshold counts as:
    /// `"slow"` or `"failure"`.
    pub cancelled_call_outcome: Option<crate::circuit_breaker::CancelledCallOutcome>,
}

impl AutumnConfig {
    pub(super) fn apply_resilience_env_overrides_with_env(&mut self, env: &dyn Env) {
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__FAILURE_RATIO_THRESHOLD",
            &mut self
                .resilience
                .circuit_breaker
                .defaults
                .failure_ratio_threshold,
        );
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__SAMPLE_WINDOW_SECS",
            &mut self.resilience.circuit_breaker.defaults.sample_window_secs,
        );
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__MINIMUM_SAMPLE_COUNT",
            &mut self
                .resilience
                .circuit_breaker
                .defaults
                .minimum_sample_count,
        );
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__OPEN_DURATION_SECS",
            &mut self.resilience.circuit_breaker.defaults.open_duration_secs,
        );
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__HALF_OPEN_TRIAL_COUNT",
            &mut self
                .resilience
                .circuit_breaker
                .defaults
                .half_open_trial_count,
        );
        let defaults = &mut self.resilience.circuit_breaker.defaults;
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__SLOW_CALL_DURATION_THRESHOLD_MS",
            &mut defaults.slow_call_duration_threshold_ms,
        );
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__SLOW_CALL_RATE_THRESHOLD",
            &mut defaults.slow_call_rate_threshold,
        );
        parse_env_option(
            env,
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__CANCELLED_CALL_OUTCOME",
            &mut defaults.cancelled_call_outcome,
        );
    }
}
