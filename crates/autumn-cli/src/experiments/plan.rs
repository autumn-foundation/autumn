//! Sample size planning for `autumn experiments plan`.
//!
//! An A/B test that stops before enough actors have enrolled usually misses
//! a real change, and one that stops on the first good-looking day reports
//! changes that are not there. The way out of both is to work out the sample
//! before the results come in. This module does that for a metric each actor
//! either meets or does not (signed up, checked out): how many actors each
//! variant needs, how long that takes at the current enrolment, and what the
//! actors enrolled so far could already show.
//!
//! The test planned for is the two-sided two-proportion z-test of each
//! treatment against the control, with the significance level split evenly
//! over the treatments. This module is pure: the database half lives in
//! `experiments.rs`.

// Actor counts become f64 for the arithmetic. Counts past 2^52 would round,
// by far less than any planning input is known to.
#![allow(clippy::cast_precision_loss)]

use std::fmt::Write as _;

use crate::srm;

/// The significance level when the caller gives none.
pub const DEFAULT_ALPHA: f64 = 0.05;

/// The chance of showing a change that is really there when the caller gives
/// none.
pub const DEFAULT_POWER: f64 = 0.8;

/// The fewest converting and the fewest non-converting actors each variant
/// must expect at the baseline rate, for the normal approximation to hold.
const MIN_EXPECTED: f64 = 5.0;

/// How far ahead the "what could you detect" table looks, in weeks.
const HORIZON_WEEKS: [u32; 4] = [1, 2, 4, 8];

/// Why a plan cannot be made from the given input.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("{0:?} is not a number or a percentage, such as 4% or 0.04")]
    NotAShare(String),
    #[error("{0:?} has no % sign and is not below 1: write {0}% if you mean percent")]
    AmbiguousShare(String),
    #[error("the baseline must be between 0% and 100% exclusive, got {0}")]
    BaselineRange(String),
    #[error("the change to detect must be above 0%, got {0}")]
    LiftRange(String),
    #[error("power must be at least 0.5 and below 1, got {0}")]
    PowerRange(String),
    #[error(
        "a change of {lift} on a baseline of {baseline} passes 100%: \
         --detect is relative, so 10% on a baseline of 4% means 4.4%"
    )]
    PastEveryone { lift: String, baseline: String },
    #[error("there is nothing to compare: fewer than two variants receive actors")]
    NoSplit,
    #[error("no variant named {0:?} receives actors, so it cannot be the control")]
    NoControl(String),
}

/// Read `4%` or `0.04`. A bare number of 1 or more is refused, since `4` could
/// mean either 4% or 400%.
fn parse_share(s: &str) -> Result<f64, PlanError> {
    let s = s.trim();
    let not_a_share = || PlanError::NotAShare(s.to_owned());
    let (digits, percent) = s
        .strip_suffix('%')
        .map_or((s, false), |d| (d.trim_end(), true));
    let value: f64 = digits.parse().map_err(|_| not_a_share())?;
    if !value.is_finite() {
        return Err(not_a_share());
    }
    if percent {
        Ok(value / 100.0)
    } else if value < 1.0 {
        Ok(value)
    } else {
        Err(PlanError::AmbiguousShare(s.to_owned()))
    }
}

/// Parse `--baseline`: a share strictly between 0% and 100%.
pub fn parse_baseline(s: &str) -> Result<f64, PlanError> {
    let share = parse_share(s)?;
    if share > 0.0 && share < 1.0 {
        Ok(share)
    } else {
        Err(PlanError::BaselineRange(s.to_owned()))
    }
}

/// Parse `--detect`: a relative change above 0%. It may pass 100%.
pub fn parse_lift(s: &str) -> Result<f64, PlanError> {
    let lift = parse_share(s)?;
    if lift > 0.0 {
        Ok(lift)
    } else {
        Err(PlanError::LiftRange(s.to_owned()))
    }
}

/// Parse `--power`: a probability of at least one half and below one.
pub fn parse_power(s: &str) -> Result<f64, PlanError> {
    let power = parse_share(s)?;
    if (0.5..1.0).contains(&power) {
        Ok(power)
    } else {
        Err(PlanError::PowerRange(s.to_owned()))
    }
}

/// What the experiment has to be able to show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Goal {
    /// The share of control actors who meet the metric.
    pub baseline: f64,
    /// The relative change to detect, or `None` to only report what is
    /// detectable.
    pub lift: Option<f64>,
    /// The chance of reporting a change when no treatment changes anything.
    pub alpha: f64,
    /// The chance of showing a change of `lift` that is really there.
    pub power: f64,
}

/// One variant that receives actors.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmPlan {
    pub name: String,
    /// The share of new actors the bucketer sends to it.
    pub share: f64,
    /// Actors enrolled so far.
    pub enrolled: u64,
    /// Actors it needs for [`Goal::lift`].
    pub needed: Option<u64>,
}

impl ArmPlan {
    fn missing(&self) -> u64 {
        self.needed.unwrap_or(0).saturating_sub(self.enrolled)
    }
}

/// The result of [`plan`].
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub goal: Goal,
    /// The variant the others are compared with.
    pub control: String,
    /// The variants that receive actors, in configuration order.
    pub arms: Vec<ArmPlan>,
    /// New actors a day, when known.
    pub per_day: Option<f64>,
    /// Days until every variant has the actors it needs.
    pub days_left: Option<f64>,
    /// The smallest relative change the actors enrolled so far can show.
    pub detectable_now: Option<f64>,
    /// The same after each of [`HORIZON_WEEKS`], when the enrolment is known.
    pub detectable_later: Vec<(u32, Option<f64>)>,
}

/// Plan an experiment over `arms` to meet `goal`, with `per_day` new actors a
/// day over all variants. `control` defaults to the variant named `control`,
/// and to the first one that receives actors when none has that name.
pub fn plan(
    arms: &[srm::Arm],
    control: Option<&str>,
    goal: Goal,
    per_day: Option<f64>,
) -> Result<Plan, PlanError> {
    let weights: Vec<u32> = arms.iter().map(|a| a.weight).collect();
    let buckets = srm::bucket_counts(&weights);
    let total: u64 = buckets.iter().sum();
    let mut arms: Vec<ArmPlan> = arms
        .iter()
        .zip(buckets)
        .filter(|(_, buckets)| *buckets > 0)
        .map(|(arm, buckets)| ArmPlan {
            name: arm.name.clone(),
            share: buckets as f64 / total as f64,
            enrolled: arm.observed,
            needed: None,
        })
        .collect();
    if arms.len() < 2 {
        return Err(PlanError::NoSplit);
    }
    let position = |name: &str| arms.iter().position(|a| a.name == name);
    let control = match control {
        Some(name) => position(name).ok_or_else(|| PlanError::NoControl(name.to_owned()))?,
        None => position("control").unwrap_or(0),
    };

    let test = Test::new(goal, arms.len() - 1);
    if let Some(lift) = goal.lift {
        if goal.baseline * (1.0 + lift) >= 1.0 {
            return Err(PlanError::PastEveryone {
                lift: percent(lift),
                baseline: percent(goal.baseline),
            });
        }
        let shares: Vec<f64> = arms.iter().map(|a| a.share).collect();
        let total = test.actors_needed(&shares, control, lift);
        for arm in &mut arms {
            // Float to int saturates, so an absurdly small change stays absurdly large.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let needed = (total * arm.share).ceil() as u64;
            arm.needed = Some(needed);
        }
    }

    let after = |days: f64| -> Option<f64> {
        let actors: Vec<f64> = arms
            .iter()
            .map(|a| (per_day.unwrap_or(0.0) * a.share).mul_add(days, a.enrolled as f64))
            .collect();
        test.smallest_detectable(&actors, control)
    };
    let detectable_now = after(0.0);
    let per_day = per_day.filter(|rate| *rate > 0.0);
    let detectable_later = if per_day.is_some() {
        HORIZON_WEEKS
            .iter()
            .map(|weeks| (*weeks, after(f64::from(*weeks) * 7.0)))
            .collect()
    } else {
        Vec::new()
    };
    let days_left = goal.lift.and(per_day).map(|rate| {
        arms.iter()
            .map(|a| a.missing() as f64 / (rate * a.share))
            .fold(0.0, f64::max)
    });

    Ok(Plan {
        goal,
        control: arms[control].name.clone(),
        arms,
        per_day,
        days_left,
        detectable_now,
        detectable_later,
    })
}

/// The two-proportion z-test the plan is for.
struct Test {
    /// The control's rate.
    baseline: f64,
    /// How many standard errors a difference must reach to be significant.
    z_alpha: f64,
    /// How many more it must be expected to reach, to get there with the
    /// wanted power.
    z_beta: f64,
}

impl Test {
    fn new(goal: Goal, treatments: usize) -> Self {
        Self {
            baseline: goal.baseline,
            z_alpha: normal_two_sided(goal.alpha / treatments as f64),
            z_beta: normal_two_sided(2.0 * (1.0 - goal.power)),
        }
    }

    /// The treatment rates a relative change of `lift` can mean. The test is
    /// two-sided, so a drop has to show as well as a rise. A drop of 100% or
    /// more, or a rise past every actor, is not a rate.
    fn changed(&self, lift: f64) -> impl Iterator<Item = f64> + use<> {
        let p = self.baseline;
        [p * (1.0 + lift), p * (1.0 - lift)]
            .into_iter()
            .filter(|rate| *rate > 0.0 && *rate < 1.0)
    }

    /// The difference in rates that `control` and `treatment` actors show with
    /// the wanted power, when the treatment's rate is `changed`.
    fn shows(&self, changed: f64, control: f64, treatment: f64) -> f64 {
        let spread = |rate: f64| rate * (1.0 - rate);
        let pooled = self.baseline.mul_add(control, changed * treatment) / (control + treatment);
        let null = (spread(pooled) * (1.0 / control + 1.0 / treatment)).sqrt();
        let real = (spread(self.baseline) / control + spread(changed) / treatment).sqrt();
        self.z_alpha.mul_add(null, self.z_beta * real)
    }

    /// The fewest actors a variant can have, however large the change.
    fn floor(&self) -> f64 {
        MIN_EXPECTED / self.baseline.min(1.0 - self.baseline)
    }

    /// The actors needed over all variants, split by `shares`, for every
    /// treatment to show a change of `lift` against the control.
    fn actors_needed(&self, shares: &[f64], control: usize, lift: f64) -> f64 {
        let floor = shares.iter().map(|s| self.floor() / s).fold(0.0, f64::max);
        treatments(shares, control)
            .flat_map(|share| {
                self.changed(lift).map(move |changed| {
                    // Every standard error shrinks with the square root of the total, so
                    // the shares stand in for the counts of a single actor.
                    let one = self.shows(changed, shares[control], share);
                    (one / (changed - self.baseline)).powi(2)
                })
            })
            .fold(floor, f64::max)
    }

    /// The smallest relative change that every treatment shows with these
    /// actors, or `None` when there are too few to show any.
    fn smallest_detectable(&self, actors: &[f64], control: usize) -> Option<f64> {
        if actors.iter().any(|n| *n < self.floor()) {
            return None;
        }
        let shown = |lift: f64| {
            treatments(actors, control).all(|treatment| {
                self.changed(lift).all(|changed| {
                    (changed - self.baseline).abs()
                        >= self.shows(changed, actors[control], treatment)
                })
            })
        };
        let (mut low, mut high) = (0.0, (1.0 / self.baseline - 1.0) * (1.0 - 1e-9));
        if !shown(high) {
            return None;
        }
        for _ in 0..100 {
            let middle = f64::midpoint(low, high);
            if shown(middle) {
                high = middle;
            } else {
                low = middle;
            }
        }
        Some(high)
    }
}

/// `values` without the control's.
fn treatments(values: &[f64], control: usize) -> impl Iterator<Item = f64> {
    values
        .iter()
        .enumerate()
        .filter(move |(i, _)| *i != control)
        .map(|(_, v)| *v)
}

/// The `z` with `P(|Z| >= z) = p` for a standard normal `Z`, by bisection:
/// `Z²` is chi-square distributed with one degree of freedom.
fn normal_two_sided(p: f64) -> f64 {
    let (mut low, mut high) = (0.0f64, 40.0f64);
    for _ in 0..100 {
        let middle = f64::midpoint(low, high);
        if srm::chi_square_survival(middle * middle, 1) > p {
            low = middle;
        } else {
            high = middle;
        }
    }
    high
}

/// `share` as a percentage with three significant digits.
fn percent(share: f64) -> String {
    let value = share * 100.0;
    let decimals = (0..12)
        .find(|d| value.abs() * 10f64.powi(*d) >= 99.95)
        .unwrap_or(12);
    let text = format!("{value:.*}", usize::try_from(decimals).unwrap_or(0));
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    format!("{text}%")
}

/// A wait in days, rounded up.
fn days(days: f64) -> String {
    match days.ceil() {
        d if d <= 1.0 => "about a day".to_owned(),
        d if d <= 730.0 => format!("about {d:.0} days"),
        d => format!("about {:.0} years", d / 365.0),
    }
}

/// Render `plan` for a terminal. `title` names what it is a plan for, and
/// `rate` says where the enrolment number comes from, or why there is none.
pub fn render_text(title: &str, rate: &str, plan: &Plan) -> String {
    let mut out = String::new();
    let Goal {
        baseline,
        lift,
        alpha,
        power,
    } = plan.goal;
    let _ = writeln!(out, "Experiment plan: {title}\n");
    let _ = writeln!(
        out,
        "  {} of the actors in {:?} are expected to meet the metric.",
        percent(baseline),
        plan.control
    );
    if let Some(lift) = lift {
        let _ = writeln!(
            out,
            "  To detect a change of {} (to {}, or down to {}):",
            percent(lift),
            percent(baseline * (1.0 + lift)),
            percent((baseline * (1.0 - lift)).max(0.0)),
        );
    }
    let _ = writeln!(out);
    render_arms(&mut out, plan);

    match plan.per_day {
        Some(per_day) => {
            let _ = writeln!(out, "\n  {per_day:.0} new actors a day ({rate}).");
        }
        None => {
            let _ = writeln!(out, "\n  No time estimate: {rate}.");
        }
    }
    if let Some(lift) = lift {
        if plan.arms.iter().all(|a| a.missing() == 0) {
            let _ = writeln!(
                out,
                "  ✓ Enough actors have enrolled to detect a change of {}.",
                percent(lift)
            );
        } else if let Some(left) = plan.days_left {
            let _ = writeln!(out, "  Enough actors in {}.", days(left));
        }
    }

    let _ = writeln!(out, "\n  Smallest change you could detect:");
    let now = std::iter::once(("now".to_owned(), plan.detectable_now));
    let later = plan.detectable_later.iter().map(|(weeks, change)| {
        let plural = if *weeks == 1 { "" } else { "s" };
        (format!("in {weeks} week{plural}"), *change)
    });
    for (when, change) in now.chain(later) {
        let change = change.map_or_else(|| "none, too few actors".to_owned(), percent);
        let _ = writeln!(out, "    {when:<10}  {change}");
    }

    let treatments = plan.arms.len() - 1;
    let split = if treatments > 1 {
        format!(", shared by {treatments} treatments")
    } else {
        String::new()
    };
    let _ = writeln!(
        out,
        "\n  Changes are relative to the baseline. Significance level {alpha}{split}; a change\n  \
         that is really there shows {} of the time. Read the result once, when the\n  \
         sample is complete: stopping early on a good day finds changes that are not real.",
        percent(power)
    );
    out
}

fn render_arms(out: &mut String, plan: &Plan) {
    let name_width = plan
        .arms
        .iter()
        .map(|a| a.name.chars().count())
        .fold("variant".len(), usize::max);
    let mut row = |name: &str, share: &str, enrolled: &str, needed: &str, missing: &str| {
        let line = if plan.goal.lift.is_some() {
            format!(
                "  {name:<name_width$}  {share:>6}  {enrolled:>10}  {needed:>10}  {missing:>10}"
            )
        } else {
            format!("  {name:<name_width$}  {share:>6}  {enrolled:>10}")
        };
        let _ = writeln!(out, "{line}");
    };
    row("variant", "share", "enrolled", "needed", "to come");
    for arm in &plan.arms {
        row(
            &arm.name,
            &percent(arm.share),
            &arm.enrolled.to_string(),
            &arm.needed.unwrap_or(0).to_string(),
            &arm.missing().to_string(),
        );
    }
}

/// Render `plan` as JSON. Rates and changes are fractions, not percentages.
pub fn render_json(experiment: Option<&str>, plan: &Plan) -> serde_json::Value {
    serde_json::json!({
        "experiment": experiment,
        "control": plan.control,
        "baseline": plan.goal.baseline,
        "detect": plan.goal.lift,
        "alpha": plan.goal.alpha,
        "power": plan.goal.power,
        "actors_per_day": plan.per_day,
        "days_left": plan.days_left,
        "detectable_now": plan.detectable_now,
        "detectable_later": plan.detectable_later.iter().map(|(weeks, change)| serde_json::json!({
            "weeks": weeks,
            "change": change,
        })).collect::<Vec<_>>(),
        "variants": plan.arms.iter().map(|a| serde_json::json!({
            "name": a.name,
            "share": a.share,
            "enrolled": a.enrolled,
            "needed": a.needed,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests;
