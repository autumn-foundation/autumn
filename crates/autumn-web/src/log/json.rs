//! The JSON log line, written in one pass.
//!
//! [`JsonLine`] and [`JsonSpanFields`] write the same bytes as
//! `tracing_subscriber::fmt::layer().json()`. The stock formatter keeps each
//! span's fields as JSON text and, for every event, parses that text into a
//! `serde_json::Value` and writes it again: two times for the current span.
//! Every request logs at least one line inside a span, so that parse was the
//! largest part of the cost of the access log. Here the text is copied.
//!
//! The stock formatter still writes the events that need more than a copy:
//! those of the `log` crate, whose metadata it must rebuild, those with an
//! error value, and any span whose stored fields are not a JSON object. Whether
//! the causes of an error are logged differs between releases of
//! `tracing-subscriber` and `tracing-serde`, so the release that the app uses
//! decides.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::span::Record;
use tracing::{Event, Subscriber};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::{Format, Json, JsonFields, Writer};
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields};
use tracing_subscriber::registry::{LookupSpan, SpanRef};

/// The target that the `log` crate bridge gives each of its events.
const LOG_CRATE_TARGET: &str = "log";

/// A scratch buffer that grew past this is freed, not kept for the next line.
const KEEP_SCRATCH_BYTES: usize = 64 * 1024;

thread_local! {
    static SCRATCH: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

/// Run `write` with this thread's empty scratch buffer.
///
/// The buffer is taken out of its slot, so a `Debug` value that logs while it
/// is formatted gets a new buffer, not this one.
fn with_scratch<T>(write: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    let mut scratch = SCRATCH.take();
    scratch.clear();
    let result = write(&mut scratch);
    if scratch.capacity() <= KEEP_SCRATCH_BYTES {
        SCRATCH.set(scratch);
    }
    result
}

/// Append `value` as JSON.
fn push_json(out: &mut Vec<u8>, value: &(impl Serialize + ?Sized)) -> fmt::Result {
    serde_json::to_writer(out, value).map_err(|_| fmt::Error)
}

fn write_utf8(writer: &mut Writer<'_>, bytes: &[u8]) -> fmt::Result {
    writer.write_str(std::str::from_utf8(bytes).map_err(|_| fmt::Error)?)
}

/// `fmt::Write` over the scratch buffer, for the timer.
struct FmtBytes<'a>(&'a mut Vec<u8>);

impl fmt::Write for FmtBytes<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

/// Event formatter with the output of `fmt::layer().json()`.
#[derive(Debug)]
pub struct JsonLine<T = SystemTime> {
    timer: T,
    /// Writes the events that this formatter does not.
    stock: Format<Json, T>,
}

impl JsonLine {
    pub(crate) fn new() -> Self {
        Self::with_timer(SystemTime)
    }
}

impl<T: Clone> JsonLine<T> {
    fn with_timer(timer: T) -> Self {
        Self {
            timer: timer.clone(),
            stock: tracing_subscriber::fmt::format().json().with_timer(timer),
        }
    }
}

/// The members of a span's stored fields, without the braces. `None` when the
/// text is not a JSON object.
fn members(fields: &str) -> Option<&str> {
    fields.strip_prefix('{')?.strip_suffix('}')
}

/// Append a span as `{<fields>,"name":"<span name>"}`. Returns `None` when the
/// stock formatter must write the event.
fn push_span<S, N>(out: &mut Vec<u8>, span: &SpanRef<'_, S>) -> Option<fmt::Result>
where
    S: for<'a> LookupSpan<'a>,
    N: for<'writer> FormatFields<'writer> + 'static,
{
    out.push(b'{');
    span.extensions()
        .get::<FormattedFields<N>>()
        .and_then(|stored| members(&stored.fields))
        .map(|members| {
            if !members.is_empty() {
                out.extend_from_slice(members.as_bytes());
                out.push(b',');
            }
        })?;
    out.extend_from_slice(b"\"name\":");
    let written = push_json(out, span.metadata().name());
    out.push(b'}');
    Some(written)
}

impl<T: FormatTime> JsonLine<T> {
    /// Write the line into `out`. Returns `None` when the stock formatter must
    /// write it.
    fn push_line<S, N>(
        &self,
        ctx: &FmtContext<'_, S, N>,
        event: &Event<'_>,
        out: &mut Vec<u8>,
    ) -> Option<fmt::Result>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
        N: for<'writer> FormatFields<'writer> + 'static,
    {
        let meta = event.metadata();
        if meta.target() == LOG_CRATE_TARGET {
            return None;
        }

        out.extend_from_slice(b"{\"timestamp\":\"");
        if let Err(error) = self
            .timer
            .format_time(&mut Writer::new(&mut FmtBytes(&mut *out)))
        {
            return Some(Err(error));
        }
        out.extend_from_slice(b"\",\"level\":\"");
        out.extend_from_slice(meta.level().as_str().as_bytes());
        out.extend_from_slice(b"\",\"fields\":{");
        let mut fields = EventFields {
            out: &mut *out,
            first: true,
            has_error: false,
            state: Ok(()),
        };
        event.record(&mut fields);
        if fields.has_error {
            return None;
        }
        if let Err(error) = fields.state {
            return Some(Err(error));
        }
        out.extend_from_slice(b"},\"target\":");
        if let Err(error) = push_json(out, meta.target()) {
            return Some(Err(error));
        }

        let entered = ctx.lookup_current();
        // An explicit parent is the event's span. The list is always the
        // spans that are entered.
        let parent = event.parent().and_then(|id| ctx.span(id));
        if let Some(current) = parent.as_ref().or(entered.as_ref()) {
            out.extend_from_slice(b",\"span\":");
            if let Err(error) = push_span::<S, N>(out, current)? {
                return Some(Err(error));
            }
            out.extend_from_slice(b",\"spans\":[");
            if let Some(leaf) = &entered {
                for (index, span) in leaf.scope().from_root().enumerate() {
                    if index > 0 {
                        out.push(b',');
                    }
                    if let Err(error) = push_span::<S, N>(out, &span)? {
                        return Some(Err(error));
                    }
                }
            }
            out.push(b']');
        }
        out.extend_from_slice(b"}\n");
        Some(Ok(()))
    }
}

impl<S, N, T> FormatEvent<S, N> for JsonLine<T>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'writer> FormatFields<'writer> + 'static,
    T: FormatTime,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let written = with_scratch(|line| {
            self.push_line(ctx, event, line)
                .map(|result| result.and_then(|()| write_utf8(&mut writer, line)))
        });
        written.unwrap_or_else(|| self.stock.format_event(ctx, writer, event))
    }
}

/// Writes an event's fields as the members of a JSON object, in the order in
/// which the event gives them.
struct EventFields<'a> {
    out: &'a mut Vec<u8>,
    first: bool,
    /// An error value came by: the stock formatter must write the event.
    has_error: bool,
    state: fmt::Result,
}

impl EventFields<'_> {
    fn push(&mut self, field: &Field, value: &(impl Serialize + ?Sized)) {
        if self.state.is_ok() {
            self.state = push_member(self.out, self.first, field.name(), value);
            self.first = false;
        }
    }
}

fn push_member(
    out: &mut Vec<u8>,
    first: bool,
    name: &str,
    value: &(impl Serialize + ?Sized),
) -> fmt::Result {
    if !first {
        out.push(b',');
    }
    push_json(out, name)?;
    out.push(b':');
    push_json(out, value)
}

impl Visit for EventFields<'_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field, &value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, &value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field, &value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, &value);
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.push(field, &format_args!("{value:?}"));
    }

    fn record_error(&mut self, _: &Field, _: &(dyn std::error::Error + 'static)) {
        self.has_error = true;
    }
}

/// Span field formatter with the output of
/// [`JsonFields`](tracing_subscriber::fmt::format::JsonFields).
///
/// The stock formatter puts the fields of a span in order of name through a
/// map. Here they are written as they come, which is the same text when a
/// span declares its fields in order of name. A span that does not, or that has
/// an error value, is written by the stock formatter.
#[derive(Debug)]
pub struct JsonSpanFields {
    stock: JsonFields,
}

impl JsonSpanFields {
    pub(crate) fn new() -> Self {
        Self {
            stock: JsonFields::new(),
        }
    }
}

impl<'writer> FormatFields<'writer> for JsonSpanFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'writer>,
        fields: R,
    ) -> fmt::Result {
        let written = with_scratch(|out| {
            out.push(b'{');
            let mut sorted = SortedFields {
                out: &mut *out,
                last: None,
                can_copy: true,
                state: Ok(()),
            };
            fields.record(&mut sorted);
            let (can_copy, state) = (sorted.can_copy, sorted.state);
            can_copy.then(|| {
                state?;
                out.push(b'}');
                write_utf8(&mut writer, out)
            })
        });
        written.unwrap_or_else(|| self.stock.format_fields(writer, fields))
    }

    /// Merge `fields` into the fields that the span already has.
    fn add_fields(
        &self,
        current: &'writer mut FormattedFields<Self>,
        fields: &Record<'_>,
    ) -> fmt::Result {
        let mut added = String::new();
        self.stock.format_fields(Writer::new(&mut added), fields)?;
        if members(&current.fields).is_none_or(str::is_empty) {
            current.fields = added;
            return Ok(());
        }
        let mut merged: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&current.fields).map_err(|_| fmt::Error)?;
        merged.extend(
            serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&added)
                .map_err(|_| fmt::Error)?,
        );
        current.fields = serde_json::to_string(&merged).map_err(|_| fmt::Error)?;
        Ok(())
    }
}

/// Writes fields while each name is greater than the one before it.
struct SortedFields<'a> {
    out: &'a mut Vec<u8>,
    last: Option<&'static str>,
    /// `false` when the stock formatter must write the fields.
    can_copy: bool,
    state: fmt::Result,
}

impl SortedFields<'_> {
    fn push(&mut self, name: &'static str, value: &(impl Serialize + ?Sized)) {
        self.can_copy &= self.last.is_none_or(|last| last < name);
        if self.can_copy && self.state.is_ok() {
            self.state = push_member(self.out, self.last.is_none(), name, value);
            self.last = Some(name);
        }
    }
}

impl Visit for SortedFields<'_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field.name(), &value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field.name(), &value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field.name(), &value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field.name(), &value);
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field.name(), value);
    }

    fn record_bytes(&mut self, field: &Field, value: &[u8]) {
        self.push(field.name(), value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let name = field.name();
        // The stock formatter leaves out the metadata of a `log` record here,
        // and the prefix of a raw identifier.
        if !name.starts_with("log.") {
            let name = name.strip_prefix("r#").unwrap_or(name);
            self.push(name, &format_args!("{value:?}"));
        }
    }

    fn record_error(&mut self, _: &Field, _: &(dyn std::error::Error + 'static)) {
        self.can_copy = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;
    use tracing_subscriber::layer::SubscriberExt as _;

    /// A fixed time, so the two formatters can be compared.
    #[derive(Clone, Debug)]
    struct FixedTime;

    impl FormatTime for FixedTime {
        fn format_time(&self, w: &mut Writer<'_>) -> fmt::Result {
            w.write_str("2026-01-02T03:04:05.678901Z")
        }
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Sink {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Sink {
        type Writer = Self;

        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }

    /// The text of `log` from the stock JSON layer and from this one. Both
    /// layers are in one subscriber, so they see the same events.
    fn both(log: impl FnOnce()) -> (String, String) {
        let (stock, ours) = (Sink::default(), Sink::default());
        let subscriber = tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_timer(FixedTime)
                    .with_writer(stock.clone()),
            )
            .with(
                tracing_subscriber::fmt::layer()
                    .fmt_fields(JsonSpanFields::new())
                    .event_format(JsonLine::with_timer(FixedTime))
                    .with_ansi(false)
                    .with_writer(ours.clone()),
            );
        tracing::subscriber::with_default(subscriber, log);
        (stock.text(), ours.text())
    }

    #[track_caller]
    fn assert_same(log: impl FnOnce()) -> String {
        let (stock, ours) = both(log);
        assert!(!stock.is_empty(), "the case logged nothing");
        assert_eq!(ours, stock);
        ours
    }

    #[test]
    fn an_event_outside_a_span_is_the_same() {
        let text = assert_same(|| tracing::info!(target: "app", count = 3, "hello"));
        assert_eq!(
            text,
            "{\"timestamp\":\"2026-01-02T03:04:05.678901Z\",\"level\":\"INFO\",\
             \"fields\":{\"message\":\"hello\",\"count\":3},\"target\":\"app\"}\n"
        );
    }

    #[test]
    fn every_level_is_the_same() {
        assert_same(|| {
            tracing::error!("e");
            tracing::warn!("w");
            tracing::info!("i");
            tracing::debug!("d");
            tracing::trace!("t");
        });
    }

    #[test]
    fn every_kind_of_field_is_the_same() {
        let error = io::Error::other("broken \"pipe\"");
        assert_same(|| {
            tracing::info!(
                text = "tab\tquote\"back\\slash\u{1}\u{7f}é\u{2028}",
                debug = ?Some("x\ny"),
                display = %"a/b",
                yes = true,
                unsigned = u64::MAX,
                signed = i64::MIN,
                wide = u128::MAX,
                float = 0.1_f64 + 0.2,
                whole = 1.0_f64,
                huge = 1e300_f64,
                nan = f64::NAN,
                infinite = f64::INFINITY,
                bytes = &b"\x00\xff"[..],
                error = &error as &dyn std::error::Error,
                none = Option::<u64>::None,
                dotted.name = 1,
                r#type = "raw",
            );
        });
    }

    #[test]
    fn nested_spans_are_the_same() {
        let text = assert_same(|| {
            let outer = tracing::info_span!("outer", a = 1, b = "two", c = ?vec![3]);
            let _outer = outer.enter();
            let _bare = tracing::info_span!("bare").entered();
            let _inner = tracing::info_span!("inner", name = "a field", z = 1.5).entered();
            tracing::info!("nested");
        });
        assert!(text.contains(r#"{"a":1,"b":"two","c":"[3]","name":"outer"}"#));
        assert!(text.contains(r#"{"name":"bare"}"#));
    }

    #[test]
    fn a_span_with_fields_out_of_order_is_the_same() {
        let text = assert_same(|| {
            let _span = tracing::info_span!("s", zebra = 1, apple = "a", r#type = ?2, mango = ?"m")
                .entered();
            tracing::info!("x");
        });
        assert!(text.contains(r#""span":{"apple":"a","mango":"\"m\"","type":"2","zebra":1"#));
    }

    #[test]
    fn fields_recorded_later_are_the_same() {
        assert_same(|| {
            let span = tracing::info_span!(
                "request",
                request_id = "r-1",
                user_id = tracing::field::Empty,
                tenant_id = tracing::field::Empty,
            );
            let _entered = span.enter();
            span.record("user_id", tracing::field::display("u \"1\""));
            tracing::info!("one");
            span.record("tenant_id", "t");
            span.record("user_id", "u2");
            tracing::info!("two");

            let empty = tracing::info_span!("empty", later = tracing::field::Empty);
            let _empty = empty.enter();
            tracing::info!("before");
            empty.record("later", 1);
            tracing::info!("after");
        });
    }

    #[test]
    fn an_explicit_parent_is_the_same() {
        assert_same(|| {
            let parent = tracing::info_span!("parent", p = 1);
            tracing::info!(parent: &parent, "no span entered");
            let _other = tracing::info_span!("other", o = 2).entered();
            tracing::info!(parent: &parent, "another span entered");
            tracing::info!(parent: None, "no parent");
        });
    }

    #[derive(Debug)]
    struct Failed(Option<Box<Self>>);

    impl fmt::Display for Failed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(if self.0.is_some() {
                "outer"
            } else {
                "root \"cause\""
            })
        }
    }

    impl std::error::Error for Failed {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.0.as_deref().map(|source| source as _)
        }
    }

    /// Whether the causes are logged depends on the versions of
    /// `tracing-subscriber` and `tracing-serde`.
    #[test]
    fn an_error_with_causes_is_the_same() {
        let error = Failed(Some(Box::new(Failed(Some(Box::new(Failed(None)))))));
        let error = &error as &(dyn std::error::Error + 'static);
        assert_same(|| tracing::info!(before = 1, error, after = 2, "in an event"));
        assert_same(|| {
            let _span = tracing::info_span!("s", a = 1, error, z = 2).entered();
            tracing::info!("in a span");
        });
        assert_same(|| {
            let span = tracing::info_span!("s", a = 1, error = tracing::field::Empty);
            span.record("error", error);
            span.in_scope(|| tracing::info!("recorded later"));
        });
    }

    /// The `log` bridge target makes the stock formatter write the event.
    #[test]
    fn an_event_with_the_log_crate_target_is_the_same() {
        assert_same(|| {
            let _span = tracing::info_span!("s", b = 1, a = 2).entered();
            tracing::info!(target: "log", "from a log record");
        });
    }

    /// A value that logs while it is formatted must not write into the line
    /// that is being built.
    #[test]
    fn a_value_that_logs_while_formatted_does_not_mix_lines() {
        struct Logs;
        impl fmt::Debug for Logs {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                with_scratch(|inner| inner.extend_from_slice(b"inner line"));
                f.write_str("value")
            }
        }
        let text = assert_same(|| tracing::info!(before = 1, v = ?Logs, after = 2));
        assert!(
            text.contains(r#""fields":{"before":1,"v":"value","after":2}"#),
            "{text}"
        );
    }

    #[test]
    fn a_large_scratch_buffer_is_not_kept() {
        with_scratch(|scratch| scratch.resize(KEEP_SCRATCH_BYTES + 1, 0));
        assert_eq!(SCRATCH.take().capacity(), 0);
        with_scratch(|scratch| scratch.push(1));
        let kept = SCRATCH.take();
        assert!(kept.capacity() > 0);
    }

    proptest! {
        #[test]
        fn any_field_value_is_the_same(
            text in any::<String>(),
            other in any::<String>(),
            number in any::<i64>(),
            float in any::<f64>(),
        ) {
            let (stock, ours) = both(|| {
                let _span = tracing::info_span!(
                    "s", a = float, b = text.as_str(), c = ?other, d = number,
                ).entered();
                tracing::info!(text = text.as_str(), other = %other, number, float, "{text}");
            });
            prop_assert_eq!(ours, stock);
        }
    }
}
