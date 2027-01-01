//! W3C Trace Context propagation and task-local scope.

use std::future::Future;

use uuid::Uuid;

tokio::task_local! {
    static CURRENT: TraceContext;
}

/// W3C trace context carried across HTTP, jobs and workers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    /// 16-byte trace identifier.
    pub trace_id: [u8; 16],
    /// 8-byte span identifier.
    pub span_id: [u8; 8],
    /// W3C trace flags (bit 0 is sampled).
    pub trace_flags: u8,
    /// Optional W3C trace state.
    pub trace_state: Option<String>,
}

impl TraceContext {
    /// Creates a root trace context with random identifiers.
    #[must_use]
    pub fn new_root() -> Self {
        Self {
            trace_id: random_trace_id(),
            span_id: random_span_id(),
            trace_flags: 0x01,
            trace_state: None,
        }
    }

    /// Creates a child span context under this context.
    #[must_use]
    pub fn child(&self) -> Self {
        Self {
            trace_id: self.trace_id,
            span_id: random_span_id(),
            trace_flags: self.trace_flags,
            trace_state: self.trace_state.clone(),
        }
    }

    /// Formats the standard `traceparent` header value.
    #[must_use]
    pub fn traceparent(&self) -> String {
        format!(
            "00-{}-{}-{:02x}",
            hex(&self.trace_id),
            hex(&self.span_id),
            self.trace_flags
        )
    }

    /// Parses `traceparent` and optional `tracestate` header values.
    #[must_use]
    pub fn from_headers(traceparent: Option<&str>, tracestate: Option<&str>) -> Option<Self> {
        let mut context = parse_traceparent(traceparent?)?;
        context.trace_state = tracestate
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        Some(context)
    }
}

/// Parses a W3C `traceparent` header.
#[must_use]
pub fn parse_traceparent(value: &str) -> Option<TraceContext> {
    let parts: Vec<&str> = value.trim().split('-').collect();
    if parts.len() != 4 || parts[0] != "00" {
        return None;
    }
    let trace_id = parse_hex::<16>(parts[1])?;
    let span_id = parse_hex::<8>(parts[2])?;
    if trace_id == [0; 16] || span_id == [0; 8] {
        return None;
    }
    let flags = u8::from_str_radix(parts[3], 16).ok()?;
    if parts[1].len() != 32 || parts[2].len() != 16 || parts[3].len() != 2 {
        return None;
    }
    Some(TraceContext {
        trace_id,
        span_id,
        trace_flags: flags,
        trace_state: None,
    })
}

/// Formats a `traceparent` header for a context.
#[must_use]
pub fn format_traceparent(context: &TraceContext) -> String {
    context.traceparent()
}

fn random_trace_id() -> [u8; 16] {
    loop {
        let bytes = *Uuid::new_v4().as_bytes();
        if bytes != [0; 16] {
            return bytes;
        }
    }
}

fn random_span_id() -> [u8; 8] {
    loop {
        let bytes = *Uuid::new_v4().as_bytes();
        let id: [u8; 8] = bytes[..8].try_into().expect("uuid slice");
        if id != [0; 8] {
            return id;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn parse_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 {
        return None;
    }
    let mut output = [0_u8; N];
    for (index, chunk) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let text = std::str::from_utf8(chunk).ok()?;
        output[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some(output)
}

/// Returns the trace context active for the current task, if any.
#[must_use]
pub fn current_trace_context() -> Option<TraceContext> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Returns the active `traceparent` header value, if any.
#[must_use]
pub fn current_traceparent() -> Option<String> {
    current_trace_context().map(|context| context.traceparent())
}

/// Runs a future with `context` as the active trace context.
pub async fn with_trace_context<F: Future>(context: TraceContext, future: F) -> F::Output {
    CURRENT.scope(context, future).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_w3c_traceparent() {
        let parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let context = parse_traceparent(parent).unwrap();
        assert_eq!(context.traceparent(), parent);
        let child = context.child();
        assert_eq!(child.trace_id, context.trace_id);
        assert_ne!(child.span_id, context.span_id);
        assert_eq!(context.trace_flags, 1);
        assert!(
            parse_traceparent("00-00000000000000000000000000000000-00f067aa0ba902b7-01").is_none()
        );
        assert!(parse_traceparent("garbage").is_none());
        assert!(
            parse_traceparent("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").is_none()
        );
    }

    #[tokio::test]
    async fn propagates_context_through_task_scope() {
        let context = TraceContext::new_root();
        assert!(current_trace_context().is_none());
        let expected = context.traceparent();
        let observed = with_trace_context(context, async { current_traceparent().unwrap() }).await;
        assert_eq!(observed, expected);
        assert!(current_trace_context().is_none());
    }
}
