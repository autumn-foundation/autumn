//! [`OutboxMessageId`]: the typed id of an outbox message (ADR 0061).

crate::typed_id::string_id! {
    /// The stable id of an outbox message.
    ///
    /// The relay sends a message with the same id each time, so a consumer
    /// keys its [`Inbox`](super::Inbox) on it. Remote delivery carries it in
    /// the [`MESSAGE_ID_HEADER`](super::MESSAGE_ID_HEADER).
    ///
    /// ```
    /// use autumn_web::outbox::OutboxMessageId;
    ///
    /// let id = OutboxMessageId::new("m1");
    /// assert_eq!(id, "m1");
    /// assert_eq!(serde_json::to_string(&id).unwrap(), "\"m1\"");
    /// ```
    pub struct OutboxMessageId;
}

#[cfg(test)]
mod tests {
    use super::OutboxMessageId;

    #[test]
    fn serde_is_a_plain_string() {
        let id = OutboxMessageId::new("m1");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"m1\"");
        let back: OutboxMessageId = serde_json::from_str("\"m1\"").unwrap();
        assert_eq!(back, id);
    }
}
