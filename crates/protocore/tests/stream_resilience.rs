// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The crate's transport retry loop and classifier over a scripted host.

use futures::future::BoxFuture;
use protocore::contracts::resilience::{ResilienceDecision, ResilienceErrorClass};
use protocore::runtime::resilience::{
    DecideArgs, FailureCatch, FailureKind, FailureView, PolicyParams, ReasonValue,
    ResiliencePolicy, TransportHost, classify_transport_error, resilient_transport_call,
    transport_retry_after_seconds, uniform_of,
};

#[derive(Clone, Debug, PartialEq)]
enum Failure {
    Timeout,
    Structural,
    Cancelled,
    GiveUp(String),
    Empty,
}

struct Host {
    script: Vec<Result<&'static str, Failure>>,
    calls: usize,
    log: Vec<String>,
    budget: Option<f64>,
    policy: ResiliencePolicy,
    cancel_sleep: bool,
}

impl Host {
    fn new(script: Vec<Result<&'static str, Failure>>) -> Self {
        Host {
            script,
            calls: 0,
            log: Vec::new(),
            budget: None,
            policy: ResiliencePolicy::new(PolicyParams {
                enabled: true,
                backoff_base_seconds: 1.0,
                backoff_max_seconds: 4.0,
                deadline_reserve_seconds: 0.0,
            }),
            cancel_sleep: false,
        }
    }
}

impl TransportHost for Host {
    type Output = &'static str;
    type Failure = Failure;

    fn invoke(&mut self) -> BoxFuture<'_, Result<&'static str, Failure>> {
        self.calls += 1;
        let next = self.script.remove(0);
        Box::pin(async move { next })
    }
    fn catch(&self, failure: &Failure) -> FailureCatch {
        match failure {
            Failure::Cancelled | Failure::GiveUp(_) => FailureCatch::Propagate,
            _ => FailureCatch::Handle,
        }
    }
    fn classify(&mut self, failure: &Failure) -> Result<ResilienceErrorClass, Failure> {
        Ok(match failure {
            Failure::Timeout => ResilienceErrorClass::TransientRetryable,
            _ => ResilienceErrorClass::DeterministicAbort,
        })
    }
    fn retry_after(&mut self, _: &Failure) -> Result<Option<f64>, Failure> {
        Ok(None)
    }
    fn idempotent(&self) -> bool {
        true
    }
    fn next_call_timeout_seconds(&self) -> f64 {
        0.0
    }
    fn has_budget(&self) -> bool {
        self.budget.is_some()
    }
    fn would_suppress(&mut self) -> BoxFuture<'_, Result<bool, Failure>> {
        let t = self.budget.unwrap_or(0.0);
        Box::pin(async move { Ok(t <= 1.0) })
    }
    fn charge(&mut self) -> BoxFuture<'_, Result<(), Failure>> {
        self.log.push("charge".into());
        if let Some(t) = self.budget.as_mut() {
            *t = (*t - 1.0).max(0.0);
        }
        Box::pin(async { Ok(()) })
    }
    fn deposit_success(&mut self) -> BoxFuture<'_, Result<(), Failure>> {
        self.log.push("deposit".into());
        Box::pin(async { Ok(()) })
    }
    fn remaining_seconds(&mut self) -> Result<Option<f64>, Failure> {
        Ok(None)
    }
    fn decide(&mut self, args: &DecideArgs) -> Result<ResilienceDecision, Failure> {
        self.policy.decide(args, &mut |lo, hi| {
            Ok::<_, Failure>(uniform_of(lo, hi, 0.0))
        })
    }
    fn on_attempt(
        &mut self,
        attempt: i64,
        class: ResilienceErrorClass,
        decision: &ResilienceDecision,
    ) -> Result<(), Failure> {
        self.log
            .push(format!("attempt {attempt} {class} {}", decision.action));
        Ok(())
    }
    fn rebuild(&mut self) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }
    fn sleep(&mut self, seconds: f64) -> BoxFuture<'_, Result<(), Failure>> {
        self.log.push(format!("sleep {seconds}"));
        let cancel = self.cancel_sleep;
        Box::pin(async move {
            if cancel {
                Err(Failure::Cancelled)
            } else {
                Ok(())
            }
        })
    }
    fn give_up(&mut self, message: String, _cause: Failure) -> Failure {
        Failure::GiveUp(message)
    }
    fn exhausted_with_no_error(&mut self) -> Failure {
        Failure::Empty
    }
}

fn run(host: &mut Host, max_attempts: i64) -> Result<&'static str, Failure> {
    futures::executor::block_on(resilient_transport_call(host, max_attempts))
}

#[test]
fn retries_a_transient_failure_after_the_backoff() {
    let mut host = Host::new(vec![Err(Failure::Timeout), Ok("ok")]);
    assert_eq!(run(&mut host, 3), Ok("ok"));
    assert_eq!(host.calls, 2);
    assert_eq!(
        host.log,
        vec!["attempt 1 transient_retryable backoff_and_retry", "sleep 1"]
    );
}

#[test]
fn gives_up_on_the_last_attempt_without_charging() {
    let mut host = Host::new(vec![Err(Failure::Timeout), Err(Failure::Timeout)]);
    host.budget = Some(10.0);
    assert_eq!(
        run(&mut host, 2),
        Err(Failure::GiveUp("attempts_exhausted".into()))
    );
    assert_eq!(host.log.iter().filter(|l| *l == "charge").count(), 1);
}

#[test]
fn a_structural_failure_is_raised_unchanged() {
    let mut host = Host::new(vec![Err(Failure::Structural), Ok("ok")]);
    assert_eq!(run(&mut host, 3), Err(Failure::Structural));
    assert_eq!(host.calls, 1);
}

#[test]
fn a_cancel_during_the_backoff_spends_no_token() {
    let mut host = Host::new(vec![Err(Failure::Timeout), Ok("ok")]);
    host.budget = Some(10.0);
    host.cancel_sleep = true;
    assert_eq!(run(&mut host, 3), Err(Failure::Cancelled));
    assert!(!host.log.iter().any(|l| l == "charge"));
    assert_eq!(host.budget, Some(10.0));
}

#[test]
fn the_budget_suppresses_a_retry() {
    let mut host = Host::new(vec![Err(Failure::Timeout); 5]);
    host.budget = Some(2.0);
    assert_eq!(
        run(&mut host, 5),
        Err(Failure::GiveUp("retry_budget_exhausted".into()))
    );
    assert_eq!(host.calls, 2);
}

#[test]
fn a_success_deposits() {
    let mut host = Host::new(vec![Ok("ok")]);
    host.budget = Some(1.0);
    assert_eq!(run(&mut host, 1), Ok("ok"));
    assert_eq!(host.log, vec!["deposit"]);
}

struct View {
    kind: FailureKind,
    message: &'static str,
    verdict: Option<ReasonValue>,
    retry_after: Option<f64>,
    verdict_retry_after: Option<Option<f64>>,
    reads: Vec<&'static str>,
}

impl FailureView for View {
    type Error = ();
    fn kind(&self) -> FailureKind {
        self.kind
    }
    fn message_lower(&mut self) -> Result<String, ()> {
        self.reads.push("message");
        Ok(self.message.to_lowercase())
    }
    fn verdict_reason(&mut self) -> Result<Option<ReasonValue>, ()> {
        self.reads.push("verdict");
        Ok(self.verdict.clone())
    }
    fn retry_after_attr(&mut self) -> Result<Option<f64>, ()> {
        Ok(self.retry_after)
    }
    fn verdict_retry_after_attr(&mut self) -> Result<Option<Option<f64>>, ()> {
        Ok(self.verdict_retry_after)
    }
}

fn view(kind: FailureKind, message: &'static str, verdict: Option<ReasonValue>) -> View {
    View {
        kind,
        message,
        verdict,
        retry_after: None,
        verdict_retry_after: None,
        reads: Vec::new(),
    }
}

#[test]
fn classification_reads_in_the_reference_order() {
    // A timeout never consults a verdict; anything else reads it first.
    let mut v = view(
        FailureKind::TransportTimeout,
        "x",
        Some(ReasonValue::Str("auth".into())),
    );
    assert_eq!(
        classify_transport_error(&mut v),
        Ok(ResilienceErrorClass::TransientRetryable)
    );
    assert_eq!(v.reads, vec!["message"]);
    let mut v = view(FailureKind::ConnectionError, "x", Some(ReasonValue::Other));
    assert_eq!(
        classify_transport_error(&mut v),
        Ok(ResilienceErrorClass::Unknown)
    );
    assert_eq!(v.reads, vec!["verdict"]);
    let mut v = view(FailureKind::TransportError, "Broken Pipe", None);
    assert_eq!(
        classify_transport_error(&mut v),
        Ok(ResilienceErrorClass::TimeoutRebuild)
    );
    let mut v = view(FailureKind::Other, "Resource_Exhausted", None);
    assert_eq!(
        classify_transport_error(&mut v),
        Ok(ResilienceErrorClass::RateLimited)
    );
}

#[test]
fn the_error_hint_wins_over_the_verdict() {
    let mut v = view(FailureKind::Other, "", None);
    v.retry_after = Some(-1.0);
    v.verdict_retry_after = Some(Some(8.0));
    assert_eq!(transport_retry_after_seconds(&mut v), Ok(Some(8.0)));
    v.retry_after = Some(2.0);
    assert_eq!(transport_retry_after_seconds(&mut v), Ok(Some(2.0)));
}
