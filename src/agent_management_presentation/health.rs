//! Bounded, process-local publisher diagnostics, separate from observation facts.
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone, Default)]
pub(crate) struct PublisherHealth(Arc<Mutex<Health>>);

struct Health {
    state: &'static str,
    attempts: u64,
    recoveries: u64,
    last_error: Option<&'static str>,
    awaiting_ack: bool,
    recovery_pending: bool,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            state: "starting",
            attempts: 0,
            recoveries: 0,
            last_error: None,
            awaiting_ack: false,
            recovery_pending: false,
        }
    }
}

impl PublisherHealth {
    fn lock(&self) -> MutexGuard<'_, Health> {
        // Diagnostics must remain readable even after an owned worker panics.
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Begin an attempt. Keep the last failure visible until its first ACK.
    pub(crate) fn attempt(&self) {
        let mut health = self.lock();
        health.attempts = health.attempts.saturating_add(1);
        health.awaiting_ack = true;
        health.state = if health.recovery_pending {
            "reconnecting"
        } else {
            "starting"
        };
    }

    /// Record the first successful ACK of the current attempt, once only.
    pub(crate) fn publishing(&self) {
        let mut health = self.lock();
        if !health.awaiting_ack {
            return;
        }
        health.awaiting_ack = false;
        if health.recovery_pending {
            health.recoveries = health.recoveries.saturating_add(1);
            health.recovery_pending = false;
        }
        health.state = "publishing";
        health.last_error = None;
    }

    pub(crate) fn reconnecting(&self, code: &str) {
        let mut health = self.lock();
        health.state = "reconnecting";
        health.last_error = Some(sanitize(code));
        health.awaiting_ack = false;
        health.recovery_pending = true;
    }

    pub(crate) fn failed(&self, code: &str) {
        let mut health = self.lock();
        health.state = "failed";
        health.last_error = Some(sanitize(code));
        health.awaiting_ack = false;
        health.recovery_pending = true;
    }

    /// Stop without discarding the last diagnostic. A new attempt is explicit.
    pub(crate) fn stopped(&self) {
        let mut health = self.lock();
        health.state = "stopped";
        health.awaiting_ack = false;
    }

    /// Copy fixed-size state, releasing the lock before serialization or any IO.
    pub(crate) fn snapshot(&self) -> Value {
        let (state, attempts, recoveries, last_error) = {
            let health = self.lock();
            (
                health.state,
                health.attempts,
                health.recoveries,
                health.last_error,
            )
        };
        json!({"state":state,"attempts":attempts,"recoveries":recoveries,"last_error":last_error})
    }
}

fn sanitize(code: &str) -> &'static str {
    match code {
        "timeout" => "timeout",
        "connection_unavailable" => "connection_unavailable",
        "incomplete_response" => "incomplete_response",
        "io_error" => "io_error",
        "view_busy" => "view_busy",
        "view_lease_expired" => "view_lease_expired",
        "presentation_refresh_needed" => "presentation_refresh_needed",
        "endpoint_replaced" => "endpoint_replaced",
        "unsafe_endpoint" => "unsafe_endpoint",
        "unsupported_protocol" => "unsupported_protocol",
        "integration_view_unsupported" => "integration_view_unsupported",
        "source_disabled" => "source_disabled",
        "integration_view_source_disabled" => "integration_view_source_disabled",
        "schema_error" => "schema_error",
        "integration_view_schema_error" => "integration_view_schema_error",
        "presentation_projection_error" => "presentation_projection_error",
        "presentation_worker_unavailable" => "presentation_worker_unavailable",
        "presentation_worker_panicked" => "presentation_worker_panicked",
        _ => "presentation_failed",
    }
}

/// Return true only for the closed four-field public health object.
/// Unlike local updates, validation rejects unknown codes rather than sanitizing.
pub(crate) fn validate(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == 4
            && matches!(
                value.get("state").and_then(Value::as_str),
                Some("starting" | "publishing" | "reconnecting" | "failed" | "stopped")
            )
            && value.get("attempts").and_then(Value::as_u64).is_some()
            && value.get("recoveries").and_then(Value::as_u64).is_some()
            && value.get("last_error").is_some_and(|error| {
                error.is_null() || error.as_str().is_some_and(|code| code == sanitize(code))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_ack_and_recovery_are_idempotent_per_attempt_and_shared() {
        let health = PublisherHealth::default();
        let worker = health.clone();
        assert_eq!(
            health.snapshot(),
            json!({
                "state":"starting","attempts":0,"recoveries":0,"last_error":null
            })
        );
        worker.publishing();
        assert_eq!(health.snapshot()["state"], "starting");
        worker.attempt();
        worker.publishing();
        worker.publishing();
        assert_eq!(health.snapshot()["recoveries"], 0);
        worker.reconnecting("timeout");
        worker.publishing();
        assert_eq!(health.snapshot()["state"], "reconnecting");
        worker.attempt();
        assert_eq!(health.snapshot()["last_error"], "timeout");
        worker.reconnecting("connection_unavailable");
        worker.attempt();
        worker.publishing();
        worker.publishing();
        assert_eq!(
            health.snapshot(),
            json!({
                "state":"publishing","attempts":3,"recoveries":1,"last_error":null
            })
        );
        worker.attempt();
        worker.publishing();
        assert_eq!(health.snapshot()["recoveries"], 1);
        assert!(validate(&health.snapshot()));
    }

    #[test]
    fn terminal_states_ignore_late_acks_and_never_retain_unknown_strings() {
        let health = PublisherHealth::default();
        health.attempt();
        health.failed("/private/path: peer supplied failure");
        health.publishing();
        assert_eq!(health.snapshot()["state"], "failed");
        assert_eq!(health.snapshot()["last_error"], "presentation_failed");
        health.stopped();
        health.publishing();
        assert_eq!(health.snapshot()["state"], "stopped");
        assert!(validate(&health.snapshot()));
        assert!(!health.snapshot().to_string().contains("private"));
    }

    #[test]
    fn counters_saturate_and_poisoned_diagnostics_remain_readable() {
        let health = PublisherHealth::default();
        let worker = health.clone();
        let _ = std::thread::spawn(move || {
            let mut inner = worker.lock();
            inner.attempts = u64::MAX;
            inner.recoveries = u64::MAX;
            panic!("owned test panic");
        })
        .join();
        health.reconnecting("io_error");
        health.attempt();
        health.publishing();
        assert_eq!(health.snapshot()["attempts"], u64::MAX);
        assert_eq!(health.snapshot()["recoveries"], u64::MAX);
        assert!(validate(&health.snapshot()));
    }

    #[test]
    fn local_allowlist_codes_roundtrip_without_peer_text() {
        let health = PublisherHealth::default();
        for code in [
            "timeout",
            "connection_unavailable",
            "incomplete_response",
            "io_error",
            "view_busy",
            "view_lease_expired",
            "presentation_refresh_needed",
            "endpoint_replaced",
            "unsafe_endpoint",
            "unsupported_protocol",
            "integration_view_unsupported",
            "source_disabled",
            "integration_view_source_disabled",
            "schema_error",
            "integration_view_schema_error",
            "presentation_projection_error",
            "presentation_worker_unavailable",
            "presentation_worker_panicked",
            "presentation_failed",
        ] {
            health.failed(code);
            let snapshot = health.snapshot();
            assert_eq!(snapshot["last_error"], code);
            assert!(validate(&snapshot));
        }
    }

    #[test]
    fn validation_rejects_missing_extra_and_malformed_fields() {
        let valid = PublisherHealth::default().snapshot();
        for (field, bad) in [
            ("state", json!("unknown")),
            ("state", Value::Null),
            ("attempts", json!(-1)),
            ("attempts", json!(1.5)),
            ("recoveries", json!("1")),
            ("recoveries", json!(false)),
            ("last_error", json!("PRIVATE-PEER-ERROR")),
            ("last_error", json!({"code":"timeout"})),
            ("unknown", json!(true)),
        ] {
            let mut value = valid.clone();
            value[field] = bad;
            assert!(!validate(&value), "{field}: {value}");
        }
        for field in ["state", "attempts", "recoveries", "last_error"] {
            let mut value = valid.clone();
            value.as_object_mut().unwrap().remove(field);
            assert!(!validate(&value));
        }
        assert!(!validate(&Value::Null));
        assert!(!validate(&json!([])));
    }
}
