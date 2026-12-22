//! Typed ids of outbound webhook subscriptions and deliveries (ADR 0061).

crate::typed_id::string_id! {
    /// The id of a [`WebhookSubscription`](super::WebhookSubscription).
    ///
    /// ```
    /// use autumn_web::webhook_outbound::WebhookSubscriptionId;
    ///
    /// let id = WebhookSubscriptionId::new("sub_1");
    /// assert_eq!(id, "sub_1");
    /// ```
    pub struct WebhookSubscriptionId;
}

crate::typed_id::string_id! {
    /// The id of a [`WebhookDeliveryLog`](super::WebhookDeliveryLog). It is
    /// the `webhook-id` header the receiver sees, the same on each retry.
    ///
    /// ```
    /// use autumn_web::webhook_outbound::WebhookDeliveryId;
    ///
    /// let id = WebhookDeliveryId::new("msg_1");
    /// assert_eq!(id, "msg_1");
    /// ```
    pub struct WebhookDeliveryId;
}

#[cfg(test)]
mod tests {
    use super::{WebhookDeliveryId, WebhookSubscriptionId};

    #[test]
    fn serde_is_a_plain_string() {
        let sub = WebhookSubscriptionId::new("s");
        assert_eq!(serde_json::to_string(&sub).unwrap(), "\"s\"");
        let back: WebhookDeliveryId = serde_json::from_str("\"d\"").unwrap();
        assert_eq!(back, "d");
    }
}
