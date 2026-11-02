// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Adaptive safety band for provider context-window budgeting.
//!
//! The local prompt-token estimator is never exact: it cannot apply the chat
//! template, it misjudges the inflation of Cyrillic inside JSON escapes, and it
//! cannot account for provider-side serialisation overhead. Traces showed a
//! 1.3% drift, which ate a fixed 512-token margin whole.
//!
//! The band closes that gap by **learning** the drift between the local
//! estimate and the provider's reported prompt tokens. Its value is subtracted
//! from the available output budget; when it is too small the adapter sees the
//! provider refuse the request for overrunning the window, widens the band, and
//! persists the new value so the next call uses the wider one.
//!
//! Operationally the band is:
//!
//! * per provider and model — different tokenizers drift differently;
//! * initialised conservatively — better to under-output than to blow the
//!   window while it is still calibrating;
//! * bounded, so neither shrinkage nor expansion can run away;
//! * smoothed towards the 95th percentile of what has been observed, so one
//!   noisy request does not collapse it and one legitimate widening sticks.
//!
//! This is the state machine. The lock that makes it safe to share, and the
//! store that makes it outlive a process, belong to the caller.

use std::collections::VecDeque;

pub const DEFAULT_INITIAL: i64 = 1024;
pub const DEFAULT_MIN_BAND: i64 = 64;
pub const DEFAULT_MAX_BAND: i64 = 4096;
pub const DEFAULT_HISTORY: i64 = 64;

/// Fixed headroom the calibrated band keeps BEYOND the observed drift, so a
/// borderline-fitting request still clears the window.
///
/// This is the `safety_overhead` the widening's invariant is written in terms
/// of, and it replaces the historical fixed 512-token margin. A scope
/// configures it; this is only the in-process default for a caller that builds
/// a band without one.
pub const DEFAULT_SAFETY_OVERHEAD: i64 = 512;

pub const EMA_WEIGHT_PRIOR: f64 = 0.7;
pub const EMA_WEIGHT_NEW: f64 = 0.3;

/// A band's state as it is written down and read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdaptiveBandSnapshot {
    pub provider: String,
    pub model: String,
    pub ema: i64,
    pub observations: Vec<i64>,
    pub min_band: i64,
    pub max_band: i64,
}

/// The band itself: what it currently is, and what it has seen.
#[derive(Clone, Debug)]
pub struct AdaptiveBand {
    provider: String,
    model: String,
    min_band: i64,
    max_band: i64,
    safety_overhead: i64,
    history: usize,
    ema: i64,
    observations: VecDeque<i64>,
}

impl AdaptiveBand {
    /// Build a band, refusing bounds that cannot describe one.
    ///
    /// The history floor is four because the percentile the band tracks says
    /// nothing at all about fewer observations than that.
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        initial: i64,
        min_band: i64,
        max_band: i64,
        history: i64,
        safety_overhead: i64,
    ) -> Result<Self, String> {
        if min_band < 0 {
            return Err("min_band must be >= 0".to_string());
        }
        if max_band < min_band {
            return Err("max_band must be >= min_band".to_string());
        }
        if history < 4 {
            return Err("history must be >= 4".to_string());
        }
        if safety_overhead < 0 {
            return Err("safety_overhead must be >= 0".to_string());
        }
        let mut band = Self {
            provider: provider.into(),
            model: model.into(),
            min_band,
            max_band,
            safety_overhead,
            history: usize::try_from(history).unwrap_or(usize::MAX),
            ema: 0,
            observations: VecDeque::new(),
        };
        band.ema = band.clamp(initial);
        Ok(band)
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn min_band(&self) -> i64 {
        self.min_band
    }

    pub fn max_band(&self) -> i64 {
        self.max_band
    }

    pub fn safety_overhead(&self) -> i64 {
        self.safety_overhead
    }

    /// The band as it stands.
    pub fn current(&self) -> i64 {
        self.ema
    }

    /// Record what a call that SUCCEEDED cost against what it was estimated at.
    ///
    /// The gap is clamped at zero because the band only has to absorb
    /// under-counting. When the estimator over-counts the band is already
    /// protective, and a zero observation is recorded instead — over time
    /// those pull the percentile down and narrow the band, which is exactly
    /// what should happen when the worst case is consistently small.
    pub fn observe_actual(&mut self, estimated: i64, actual: i64) {
        let gap = actual.saturating_sub(estimated).max(0);
        self.push_observation(gap);
        self.ema = self.clamp(self.compute_target());
    }

    /// Widen the band immediately after the provider refuses a request.
    ///
    /// The provider said the request totalled `provider_reported_total` against
    /// a window of `context_window`. The local plan allocated
    /// `estimated_prompt + requested_max_tokens + current`, which the provider
    /// considered an overshoot. The new band must be wide enough that
    /// `estimated_prompt + requested_max_tokens + new >= provider_reported_total
    /// + safety_overhead`, so what the band must cover is
    ///
    /// ```text
    /// shortfall = max(0, provider_reported_total + safety_overhead
    ///                    - estimated_prompt - requested_max_tokens)
    /// ```
    ///
    /// Reading the shortfall as `provider_reported_total - estimated_prompt` —
    /// never looking at the requested output budget — over-counts the drift by
    /// the WHOLE output budget. For an 8k-prompt, 2k-output request that fit
    /// and reported a few hundred tokens of drift, that treats the entire 2k
    /// of output as drift and over-widens the band, shrinking the output budget
    /// on every call after it. The band absorbs only the gap between the
    /// provider's total (plus the fixed overhead) and what the plan already
    /// accounted for.
    ///
    /// The window caps the result: the band can never need to be so wide that
    /// the allocation it is budgeted against would exceed the window.
    ///
    /// The widening is bounded per step to four times the current band, so one
    /// refusal multiplies the band but does not saturate it, and the real
    /// shortfall is seeded as an observation so that later successes narrow it
    /// again.
    pub fn observe_400(
        &mut self,
        requested_max_tokens: i64,
        estimated_prompt: i64,
        provider_reported_total: i64,
        context_window: i64,
    ) {
        // In i128: the totals come from a provider's refusal and the window
        // from the snapshot, neither is bounded above, and the reference does
        // this arithmetic on Python ints. Every result below is clamped back
        // into the band, or capped by the window, before it is stored.
        let wide = i128::from;
        let mut shortfall = (wide(provider_reported_total) + wide(self.safety_overhead)
            - wide(estimated_prompt)
            - wide(requested_max_tokens))
        .max(0);
        // The band sits on top of the prompt and the output budget; it can
        // never usefully exceed the room the window leaves above those.
        let window_headroom =
            (wide(context_window) - wide(estimated_prompt) - wide(requested_max_tokens)).max(0);
        shortfall = shortfall.min(window_headroom);
        let doubled = wide(self.ema) * 2;
        let step_cap = if self.ema > 0 {
            wide(self.ema) * 4
        } else {
            wide(self.max_band)
        };
        let mut target = doubled.max(step_cap.min(shortfall.max(wide(self.min_band))));
        if window_headroom > 0 {
            target = target.min(window_headroom);
        }
        let target = target.clamp(wide(self.min_band), wide(self.max_band));
        self.ema = i64::try_from(target).unwrap_or(self.max_band);
        if shortfall > 0 {
            self.push_observation(i64::try_from(shortfall).unwrap_or(i64::MAX));
        }
    }

    /// The band's state, ready to be written somewhere it outlives the process.
    pub fn snapshot(&self) -> AdaptiveBandSnapshot {
        AdaptiveBandSnapshot {
            provider: self.provider.clone(),
            model: self.model.clone(),
            ema: self.ema,
            observations: self.observations.iter().copied().collect(),
            min_band: self.min_band,
            max_band: self.max_band,
        }
    }

    /// Take on the observations a stored snapshot carried.
    pub fn restore_observations(&mut self, observations: &[i64]) {
        for value in observations {
            self.push_observation(*value);
        }
    }

    fn push_observation(&mut self, value: i64) {
        if self.history == 0 {
            return;
        }
        if self.observations.len() == self.history {
            self.observations.pop_front();
        }
        self.observations.push_back(value);
    }

    pub fn clamp(&self, value: i64) -> i64 {
        value.clamp(self.min_band, self.max_band)
    }

    /// Where the band is heading: the 95th percentile of what has been seen,
    /// smoothed against where it already is.
    ///
    /// The percentile rather than the mean, because the band has to cover the
    /// worst case and an average one hides it.
    pub fn compute_target(&self) -> i64 {
        if self.observations.is_empty() {
            return self.ema;
        }
        let mut ordered: Vec<i64> = self.observations.iter().copied().collect();
        ordered.sort_unstable();
        let index = (ordered.len() - 1).min((0.95 * ordered.len() as f64) as usize);
        let p95 = ordered[index];
        let smoothed = EMA_WEIGHT_PRIOR * self.ema as f64 + EMA_WEIGHT_NEW * p95 as f64;
        smoothed as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band(initial: i64, min_band: i64, max_band: i64, overhead: i64) -> AdaptiveBand {
        AdaptiveBand::new(
            "vllm",
            "Qwen",
            initial,
            min_band,
            max_band,
            DEFAULT_HISTORY,
            overhead,
        )
        .expect("bounds")
    }

    #[test]
    fn bounds_that_cannot_describe_a_band_are_refused() {
        assert!(AdaptiveBand::new("p", "m", 1, -1, 10, 64, 0).is_err());
        assert!(AdaptiveBand::new("p", "m", 1, 10, 9, 64, 0).is_err());
        assert!(AdaptiveBand::new("p", "m", 1, 0, 10, 3, 0).is_err());
        assert!(AdaptiveBand::new("p", "m", 1, 0, 10, 64, -1).is_err());
        assert!(AdaptiveBand::new("p", "m", 1, 0, 10, 4, 0).is_ok());
    }

    #[test]
    fn readings_at_the_edge_of_the_range_stay_inside_the_band() {
        let mut wide = band(i64::MAX, 1, i64::MAX, i64::MAX);
        wide.observe_400(1, 0, i64::MAX, i64::MAX);
        assert_eq!(wide.ema, i64::MAX - 1);
        wide.observe_400(0, 0, i64::MAX, i64::MAX);
        assert_eq!(wide.ema, i64::MAX);
        wide.observe_actual(i64::MIN, i64::MAX);
        assert!(wide.ema >= 1);
    }

    #[test]
    fn the_initial_value_is_the_band_once_it_is_in_bounds() {
        assert_eq!(band(1024, 64, 4096, 512).current(), 1024);
        assert_eq!(band(1, 64, 4096, 512).current(), 64);
        assert_eq!(band(99999, 64, 4096, 512).current(), 4096);
    }

    #[test]
    fn a_refusal_that_reported_no_real_drift_only_doubles() {
        let mut b = band(512, DEFAULT_MIN_BAND, 8192, DEFAULT_SAFETY_OVERHEAD);
        b.observe_400(2000, 8000, 8200, 10000);
        assert_eq!(b.current(), 1024);
        assert!(b.snapshot().observations.is_empty());
    }

    #[test]
    fn an_over_count_does_not_widen_pathologically() {
        let mut b = band(
            512,
            DEFAULT_MIN_BAND,
            DEFAULT_MAX_BAND,
            DEFAULT_SAFETY_OVERHEAD,
        );
        b.observe_400(1000, 10000, 9000, 20000);
        assert_eq!(b.current(), 1024);
    }

    #[test]
    fn the_seeded_observation_is_the_drift_and_not_the_output_budget() {
        let mut b = band(512, DEFAULT_MIN_BAND, DEFAULT_MAX_BAND, 512);
        b.observe_400(2000, 8000, 12000, 20000);
        assert!(b.snapshot().observations.contains(&2512));
    }

    #[test]
    fn a_large_output_budget_is_not_read_as_drift() {
        let mut b = band(512, DEFAULT_MIN_BAND, 32_768, 512);
        b.observe_400(40_000, 10_000, 10_000 + 40_000 + 300, 131_072);
        assert_eq!(b.current(), 1024);
        let observed = b.snapshot().observations;
        assert!(observed.iter().all(|obs| *obs < 40_000));
        assert!(!observed.contains(&40_300));
    }

    #[test]
    fn the_window_caps_how_wide_the_band_can_get() {
        let mut b = band(512, DEFAULT_MIN_BAND, 8192, 512);
        b.observe_400(2_000, 7_000, 50_000, 10_000);
        assert!(b.current() <= 1_000);
    }

    #[test]
    fn genuine_drift_still_widens_the_band() {
        let mut b = band(512, DEFAULT_MIN_BAND, 32_768, 512);
        b.observe_400(1_000, 8_000, 8_000 + 1_000 + 5_000, 131_072);
        assert!(b.current() > 512);
        assert!(b.snapshot().observations.contains(&5_512));
    }

    #[test]
    fn successful_calls_narrow_the_band_and_stop_at_the_floor() {
        let mut b = AdaptiveBand::new("vllm", "Qwen", 1024, 64, 4096, 10, 512).expect("bounds");
        for _ in 0..20 {
            b.observe_actual(1000, 1010);
        }
        assert!(b.current() < 1024);

        let mut floor = AdaptiveBand::new("vllm", "Qwen", 64, 64, 4096, 64, 512).expect("bounds");
        for _ in 0..50 {
            floor.observe_actual(1000, 1000);
        }
        assert_eq!(floor.current(), 64);
    }

    #[test]
    fn the_ceiling_holds_against_an_enormous_refusal() {
        let mut b = band(1024, DEFAULT_MIN_BAND, 4096, DEFAULT_SAFETY_OVERHEAD);
        b.observe_400(10_000, 20_000, 100_000, 50_000);
        assert_eq!(b.current(), 4096);
    }

    #[test]
    fn the_history_keeps_only_the_most_recent_observations() {
        let mut b = AdaptiveBand::new("p", "m", 1024, 0, 4096, 4, 0).expect("bounds");
        for value in 1..=6 {
            b.observe_actual(0, value * 100);
        }
        assert_eq!(b.snapshot().observations, vec![300, 400, 500, 600]);
    }

    #[test]
    fn a_restored_snapshot_carries_its_observations_back() {
        let mut b = band(1024, 64, 4096, 512);
        b.restore_observations(&[10, 20, 30]);
        let snapshot = b.snapshot();
        assert_eq!(snapshot.observations, vec![10, 20, 30]);
        assert_eq!(snapshot.provider, "vllm");
        assert_eq!(snapshot.model, "Qwen");
        assert_eq!(snapshot.ema, 1024);
        assert_eq!(snapshot.min_band, 64);
        assert_eq!(snapshot.max_band, 4096);
    }
}
