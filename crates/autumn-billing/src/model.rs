//! Provider-neutral mirror records.
//!
//! The provider stays the source of truth. These records are the local,
//! read-optimized copy the gate and the routes read.

use std::fmt;

use autumn_web::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::money::Money;
use crate::plan::PlanId;

/// An opaque identifier issued by the provider (`cus_…`, `sub_…`, `price_…`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderId(String);

impl ProviderId {
    /// Build a provider id.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as a string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for ProviderId {
    fn from(id: &str) -> Self {
        Self::new(id)
    }
}

impl From<String> for ProviderId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

autumn_web::__string_id! {
    /// A mirrored customer's local id ([`Customer::id`]).
    ///
    /// Not the provider's id: that is a [`ProviderId`]. Swapping the two no
    /// longer compiles.
    pub struct CustomerId;
}

autumn_web::__string_id! {
    /// A mirrored subscription's local id ([`Subscription::id`]).
    pub struct SubscriptionId;
}

autumn_web::__string_id! {
    /// A mirrored invoice's local id ([`Invoice::id`]).
    pub struct InvoiceId;
}

/// Lifecycle status of a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SubscriptionStatus {
    /// Created, first payment not complete.
    Incomplete,
    /// First payment window expired.
    IncompleteExpired,
    /// In a trial period.
    Trialing,
    /// Paid and current.
    Active,
    /// Collection paused.
    Paused,
    /// The latest invoice failed; dunning in progress.
    PastDue,
    /// Dunning exhausted; not paid.
    Unpaid,
    /// Ended.
    Canceled,
}

impl SubscriptionStatus {
    /// Stable `snake_case` name (also the stored form).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::IncompleteExpired => "incomplete_expired",
            Self::Trialing => "trialing",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::PastDue => "past_due",
            Self::Unpaid => "unpaid",
            Self::Canceled => "canceled",
        }
    }

    /// Parse the stored form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "incomplete" => Self::Incomplete,
            "incomplete_expired" => Self::IncompleteExpired,
            "trialing" => Self::Trialing,
            "active" => Self::Active,
            "paused" => Self::Paused,
            "past_due" => Self::PastDue,
            "unpaid" => Self::Unpaid,
            "canceled" => Self::Canceled,
            _ => return None,
        })
    }

    /// Precedence for same-instant events: a higher rank never yields to a
    /// lower one. Terminal states rank highest.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Incomplete => 0,
            Self::Paused => 1,
            Self::Trialing => 2,
            Self::Active => 3,
            Self::PastDue => 4,
            Self::Unpaid => 5,
            Self::IncompleteExpired => 6,
            Self::Canceled => 7,
        }
    }

    /// `true` for a subscription the provider still bills (not ended).
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Trialing | Self::Active | Self::PastDue | Self::Paused | Self::Incomplete
        )
    }

    /// `true` for a state that cannot be left by a later event on the same
    /// subscription.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Canceled | Self::IncompleteExpired)
    }
}

/// Status of an invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum InvoiceStatus {
    /// Not finalized.
    Draft,
    /// Awaiting payment.
    Open,
    /// Paid in full.
    Paid,
    /// Will not be paid.
    Uncollectible,
    /// Voided.
    Void,
}

impl InvoiceStatus {
    /// Stable `snake_case` name (also the stored form).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Open => "open",
            Self::Paid => "paid",
            Self::Uncollectible => "uncollectible",
            Self::Void => "void",
        }
    }

    /// Parse the stored form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "draft" => Self::Draft,
            "open" => Self::Open,
            "paid" => Self::Paid,
            "uncollectible" => Self::Uncollectible,
            "void" => Self::Void,
            _ => return None,
        })
    }

    /// Precedence for same-instant events.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Draft => 0,
            Self::Open => 1,
            Self::Uncollectible => 2,
            Self::Void => 3,
            Self::Paid => 4,
        }
    }
}

/// A mirrored customer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Customer {
    /// Local id (UUID string).
    pub id: CustomerId,
    /// Application user id from the session, when linked. Under Autumn's
    /// tenancy feature this is the tenant-scoped identity, not the bare
    /// session id — see [`crate::hooks::BillingHooks::recipient_for`].
    pub user_id: Option<String>,
    /// Provider name (`stripe`).
    pub provider: String,
    /// Provider customer id.
    pub provider_customer_id: ProviderId,
    /// Email known to the provider.
    pub email: Option<String>,
    /// Creation time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub created_at: Timestamp,
    /// Last update time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub updated_at: Timestamp,
}

impl Customer {
    /// Build a row with no user link and no email. `now` is the app clock.
    #[must_use]
    pub fn new(
        id: impl Into<CustomerId>,
        provider: impl Into<String>,
        provider_customer_id: impl Into<ProviderId>,
        now: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            user_id: None,
            provider: provider.into(),
            provider_customer_id: provider_customer_id.into(),
            email: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Link the application user.
    #[must_use]
    pub fn with_user(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// Set the email.
    #[must_use]
    pub fn with_email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }
}

/// A mirrored subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Subscription {
    /// Local id (UUID string).
    pub id: SubscriptionId,
    /// Local customer id.
    pub customer_id: CustomerId,
    /// Provider subscription id.
    pub provider_subscription_id: ProviderId,
    /// Provider price id of the first item.
    pub provider_price_id: Option<ProviderId>,
    /// Catalog plan resolved from the price id, when known.
    pub plan_id: Option<PlanId>,
    /// Status.
    pub status: SubscriptionStatus,
    /// Seat quantity.
    pub quantity: i64,
    /// End of the current billing period.
    #[serde(default, with = "autumn_web::time::compat::serde_autosi_option")]
    pub current_period_end: Option<Timestamp>,
    /// Cancels at period end.
    pub cancel_at_period_end: bool,
    /// Provider time of the last event applied.
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub last_event_at: Timestamp,
    /// Creation time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub created_at: Timestamp,
    /// Last update time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub updated_at: Timestamp,
}

impl Subscription {
    /// Build a row with quantity 1, no price, no plan and no period end.
    /// `now` is the app clock.
    #[must_use]
    pub fn new(
        id: impl Into<SubscriptionId>,
        customer_id: impl Into<CustomerId>,
        provider_subscription_id: impl Into<ProviderId>,
        status: SubscriptionStatus,
        last_event_at: Timestamp,
        now: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            customer_id: customer_id.into(),
            provider_subscription_id: provider_subscription_id.into(),
            provider_price_id: None,
            plan_id: None,
            status,
            quantity: 1,
            current_period_end: None,
            cancel_at_period_end: false,
            last_event_at,
            created_at: now,
            updated_at: now,
        }
    }

    /// Set the provider price id.
    #[must_use]
    pub fn with_price(mut self, price_id: impl Into<ProviderId>) -> Self {
        self.provider_price_id = Some(price_id.into());
        self
    }

    /// Set the catalog plan.
    #[must_use]
    pub fn with_plan(mut self, plan_id: impl Into<PlanId>) -> Self {
        self.plan_id = Some(plan_id.into());
        self
    }

    /// Set the seat quantity.
    #[must_use]
    pub const fn with_quantity(mut self, quantity: i64) -> Self {
        self.quantity = quantity;
        self
    }

    /// Set the period end.
    #[must_use]
    pub const fn with_period_end(mut self, end: Timestamp) -> Self {
        self.current_period_end = Some(end);
        self
    }

    /// Set `cancel_at_period_end`.
    #[must_use]
    pub const fn with_cancel_at_period_end(mut self, cancel: bool) -> Self {
        self.cancel_at_period_end = cancel;
        self
    }
}

/// A mirrored invoice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Invoice {
    /// Local id (UUID string).
    pub id: InvoiceId,
    /// Local customer id.
    pub customer_id: CustomerId,
    /// Local subscription id, when the invoice belongs to one.
    pub subscription_id: Option<SubscriptionId>,
    /// Provider subscription id. Kept when the subscription is not yet
    /// mirrored, so mirroring it can link this invoice later. Absent in
    /// JSON from older versions.
    #[serde(default)]
    pub provider_subscription_id: Option<ProviderId>,
    /// Provider invoice id.
    pub provider_invoice_id: ProviderId,
    /// Status.
    pub status: InvoiceStatus,
    /// Amount due.
    pub amount_due: Money,
    /// Amount paid.
    pub amount_paid: Money,
    /// Provider payment attempts so far.
    pub attempt_count: i64,
    /// Provider's own next attempt time, when reported.
    #[serde(default, with = "autumn_web::time::compat::serde_autosi_option")]
    pub next_payment_attempt: Option<Timestamp>,
    /// Provider time of the last event applied.
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub last_event_at: Timestamp,
    /// Creation time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub created_at: Timestamp,
    /// Last update time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub updated_at: Timestamp,
}

impl Invoice {
    /// Build a row with no subscription link and no provider attempts.
    /// `now` is the app clock.
    #[must_use]
    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a required column; the optional ones use `with_*`"
    )]
    pub fn new(
        id: impl Into<InvoiceId>,
        customer_id: impl Into<CustomerId>,
        provider_invoice_id: impl Into<ProviderId>,
        status: InvoiceStatus,
        amount_due: Money,
        amount_paid: Money,
        last_event_at: Timestamp,
        now: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            customer_id: customer_id.into(),
            subscription_id: None,
            provider_subscription_id: None,
            provider_invoice_id: provider_invoice_id.into(),
            status,
            amount_due,
            amount_paid,
            attempt_count: 0,
            next_payment_attempt: None,
            last_event_at,
            created_at: now,
            updated_at: now,
        }
    }

    /// Link the local subscription.
    #[must_use]
    pub fn with_subscription(mut self, subscription_id: impl Into<SubscriptionId>) -> Self {
        self.subscription_id = Some(subscription_id.into());
        self
    }

    /// Set the provider subscription id.
    #[must_use]
    pub fn with_provider_subscription(mut self, id: impl Into<ProviderId>) -> Self {
        self.provider_subscription_id = Some(id.into());
        self
    }

    /// Set the provider attempt count.
    #[must_use]
    pub const fn with_attempt_count(mut self, count: i64) -> Self {
        self.attempt_count = count;
        self
    }

    /// Set the provider's next attempt time.
    #[must_use]
    pub const fn with_next_payment_attempt(mut self, at: Timestamp) -> Self {
        self.next_payment_attempt = Some(at);
        self
    }
}

/// State of a dunning schedule row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DunningState {
    /// A retry is scheduled at `next_attempt_at`.
    Pending,
    /// A retry is in flight.
    Running,
    /// The invoice was paid.
    Recovered,
    /// All retries failed.
    Exhausted,
    /// The subscription ended before recovery.
    Canceled,
}

impl DunningState {
    /// Stable `snake_case` name (also the stored form).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Recovered => "recovered",
            Self::Exhausted => "exhausted",
            Self::Canceled => "canceled",
        }
    }

    /// Parse the stored form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "recovered" => Self::Recovered,
            "exhausted" => Self::Exhausted,
            "canceled" => Self::Canceled,
            _ => return None,
        })
    }
}

/// The dunning schedule for one invoice. The store row is the truth; the
/// retry job only reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DunningAttempt {
    /// Local invoice id (primary key).
    pub invoice_id: InvoiceId,
    /// Local customer id.
    pub customer_id: CustomerId,
    /// Local subscription id.
    pub subscription_id: Option<SubscriptionId>,
    /// Number of the next retry to run (1-based).
    pub attempt: i64,
    /// When the next retry is due.
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub next_attempt_at: Timestamp,
    /// State.
    pub state: DunningState,
    /// Last update time (app clock).
    #[serde(with = "autumn_web::time::compat::serde_autosi")]
    pub updated_at: Timestamp,
}

impl DunningAttempt {
    /// Build a schedule row with no subscription link.
    #[must_use]
    pub fn new(
        invoice_id: impl Into<InvoiceId>,
        customer_id: impl Into<CustomerId>,
        attempt: i64,
        next_attempt_at: Timestamp,
        state: DunningState,
        updated_at: Timestamp,
    ) -> Self {
        Self {
            invoice_id: invoice_id.into(),
            customer_id: customer_id.into(),
            subscription_id: None,
            attempt,
            next_attempt_at,
            state,
            updated_at,
        }
    }

    /// Set the local subscription id.
    #[must_use]
    pub fn with_subscription(mut self, subscription_id: impl Into<SubscriptionId>) -> Self {
        self.subscription_id = Some(subscription_id.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use autumn_web::time::{SignedDuration, Timestamp};

    use super::{DunningAttempt, DunningState, Subscription, SubscriptionStatus};

    fn at_millis(millis: i64) -> Timestamp {
        Timestamp::from_second(1_700_000_000).expect("in range")
            + SignedDuration::from_millis(millis)
    }

    /// Timestamps serialize with a 0, 3, 6 or 9 digit fraction and `Z`, the
    /// text earlier versions stored, so stored JSON compares equal.
    #[test]
    fn timestamps_serialize_with_whole_digit_groups() {
        let row = DunningAttempt::new(
            "inv",
            "cust",
            1,
            at_millis(120),
            DunningState::Pending,
            at_millis(0),
        );
        let json = serde_json::to_value(&row).expect("serialize");
        assert_eq!(json["next_attempt_at"], "2023-11-14T22:13:20.120Z");
        assert_eq!(json["updated_at"], "2023-11-14T22:13:20Z");
        let back: DunningAttempt = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, row);
    }

    /// An absent optional timestamp reads as `None`, and `None` writes `null`.
    #[test]
    fn optional_timestamps_default_to_none() {
        let row = Subscription::new(
            "sub",
            "cust",
            "sub_1",
            SubscriptionStatus::Active,
            at_millis(0),
            at_millis(0),
        );
        let mut json = serde_json::to_value(&row).expect("serialize");
        assert_eq!(json["current_period_end"], serde_json::Value::Null);
        json.as_object_mut()
            .expect("object")
            .remove("current_period_end");
        let back: Subscription = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back.current_period_end, None);

        let ended = row.with_period_end(at_millis(1_500));
        let json = serde_json::to_value(&ended).expect("serialize");
        assert_eq!(json["current_period_end"], "2023-11-14T22:13:21.500Z");
        let back: Subscription = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, ended);
    }
}
