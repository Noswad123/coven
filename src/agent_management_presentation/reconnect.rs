//! Normal-only lease supervision. No failed request or uncertain owner is replayed.
use super::*;

pub(super) struct Attempt<'a> {
    pub(super) endpoint: &'a socket::Endpoint,
    health: &'a health::PublisherHealth,
    first_ack: Option<Instant>,
    sustained: bool,
}

impl Attempt<'_> {
    pub(super) fn ack(&mut self) {
        let now = Instant::now();
        let first = *self.first_ack.get_or_insert(now);
        self.sustained |= now.duration_since(first) >= Duration::from_secs(5);
        self.health.publishing();
    }
}

#[derive(Default)]
struct Backoff(usize);

impl Backoff {
    fn next(&mut self, sustained: bool) -> Duration {
        if sustained {
            self.0 = 0;
        }
        let millis = [250, 500, 1000, 2000, 4000, 5000][self.0];
        self.0 = (self.0 + 1).min(5);
        Duration::from_millis(millis)
    }
}

pub(super) fn retryable(error: &Failure) -> bool {
    !error.interrupted
        && matches!(
            error.code.as_str(),
            "timeout"
                | "incomplete_response"
                | "connection_unavailable"
                | "view_busy"
                | "view_lease_expired"
                | REFRESH_NEEDED
        )
}

pub(super) fn worker_report(
    request: &PresentationRequest,
    model: &Mutex<Value>,
    stop: &Stop,
    naming: &AtomicU64,
    health: &health::PublisherHealth,
) -> Value {
    #[cfg(unix)]
    {
        crate::platform::observation_socket::with_connection_classification(|| {
            supervise(request, model, stop, naming, health)
        })
    }
    #[cfg(not(unix))]
    {
        supervise(request, model, stop, naming, health)
    }
}

fn supervise(
    request: &PresentationRequest,
    model: &Mutex<Value>,
    stop: &Stop,
    naming: &AtomicU64,
    health: &health::PublisherHealth,
) -> Value {
    let mut report = json!({"outcome":"completed","authorization":"none",
        "selection":"read_only_reported_record_details","frames":0,"polls":0,
        "cleanup":"not_opened","diagnostics":[]});
    let mut pinned = None;
    let mut backoff = Backoff::default();
    while !stop.interrupted() {
        health.attempt();
        let mut sustained = false;
        let result = (|| {
            if pinned.is_none() {
                pinned = Some(socket::select(&request.socket)?);
            }
            let mut attempt = Attempt {
                endpoint: pinned.as_ref().expect("selected endpoint"),
                health,
                first_ack: None,
                sustained: false,
            };
            let result = run_attempt(
                request,
                model,
                stop,
                &mut report,
                Some(naming),
                Some(&mut attempt),
            );
            sustained = attempt.sustained;
            result
        })();
        match result {
            Ok(()) => break,
            Err(error) if error.interrupted => break,
            Err(error) => {
                report["diagnostics"] = json!([error.code]);
                if stop.interrupted() {
                    // Shutdown prevents retries, not diagnostics from bounded
                    // NoCancel cleanup. stopped() retains this last failure.
                    health.failed(&error.code);
                    break;
                }
                if !retryable(&error) {
                    health.failed(&error.code);
                    report["outcome"] = json!(if error.delivery == Delivery::Uncertain {
                        "uncertain"
                    } else {
                        "failed"
                    });
                    report["health"] = health.snapshot();
                    return report;
                }
                health.reconnecting(&error.code);
                pause(stop, backoff.next(sustained));
            }
        }
    }
    health.stopped();
    report["outcome"] = json!("stopped");
    report["health"] = health.snapshot();
    report
}

#[cfg(test)]
#[path = "reconnect_tests.rs"]
mod tests;
