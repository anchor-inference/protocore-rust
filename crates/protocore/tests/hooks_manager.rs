// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lifecycle registry's bookkeeping and its edges: disposal, owners,
//! points, order of `registrations()`, a refused registration, the port, a
//! handler of the wrong shape, a native timeout on a manual clock, and the
//! error behind a `next` that its implementation did not report.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use protocore::contracts::middleware::{LifecycleContext, LifecycleVerdict, RegistrationKind};
use protocore::contracts::types::HookEvent;
use protocore::exec::clock::ManualTimer;
use protocore::hooks::manager::{HandlerAnswer, NEXT_FAILED};
use protocore::hooks::{HookManager, refuse_lifecycle_when_disabled};
use protocore::ports::hooks::{AroundNext, Handler, RegisterArgs};
use protocore::ports::{HostValue, PortError};
use serde_json::Value;

fn noop() -> Handler {
    Handler::Lifecycle(Arc::new(|_| Box::pin(async { Ok(HostValue::new(())) })))
}

fn args(owner: &str, priority: i64) -> RegisterArgs {
    RegisterArgs {
        owner: owner.into(),
        priority: Some(priority),
        ..RegisterArgs::default()
    }
}

#[test]
fn disposal_owners_and_points() {
    let manager = HookManager::new();
    let first = manager
        .register(
            HookEvent::PreToolUse,
            RegistrationKind::Observe,
            noop(),
            args("a", 100),
        )
        .unwrap();
    manager
        .register(
            HookEvent::PreToolUse,
            RegistrationKind::Observe,
            noop(),
            args("a", 5),
        )
        .unwrap();
    manager
        .register(
            HookEvent::PostToolUse,
            RegistrationKind::Notify,
            noop(),
            args("b", 1),
        )
        .unwrap();
    assert_eq!(manager.owners(), ["a", "b"]);
    let order: Vec<(HookEvent, i64, i64)> = manager
        .registrations(None)
        .iter()
        .map(|r| (r.point, r.priority, r.seq))
        .collect();
    assert_eq!(
        order,
        [
            (HookEvent::PostToolUse, 1, 2),
            (HookEvent::PreToolUse, 5, 1),
            (HookEvent::PreToolUse, 100, 0)
        ]
    );
    assert_eq!(
        manager.points(),
        [HookEvent::PostToolUse, HookEvent::PreToolUse]
    );
    assert!(first.dispose());
    assert!(!first.dispose());
    assert!(first.disposed());
    assert_eq!(
        format!("{first:?}"),
        "<LifecycleDisposer a@pre_tool_use disposed>"
    );
    assert_eq!(manager.dispose_owner("a"), 1);
    assert_eq!(manager.points(), [HookEvent::PostToolUse]);
    assert_eq!(manager.dispose_owner("nobody"), 0);
    assert!(
        manager
            .register(
                HookEvent::PreToolUse,
                RegistrationKind::Observe,
                noop(),
                args("", 1)
            )
            .is_err()
    );
    assert_eq!(
        refuse_lifecycle_when_disabled(false),
        Err("lifecycle_hooks_disabled")
    );
    assert_eq!(refuse_lifecycle_when_disabled(true), Ok(()));
}

#[tokio::test]
async fn a_handler_of_the_wrong_shape_denies() {
    let manager = HookManager::new();
    manager
        .register(
            HookEvent::PreToolUse,
            RegistrationKind::Decide,
            Handler::Around(Arc::new(|_, _| Box::pin(async { Ok(HostValue::new(())) }))),
            args("shape", 1),
        )
        .unwrap();
    let outcome = manager
        .dispatch(LifecycleContext::new(HookEvent::PreToolUse))
        .await
        .unwrap();
    assert_eq!(outcome.verdict, LifecycleVerdict::Deny);
    assert!(
        outcome.reason.starts_with("shape: TypeError: "),
        "{}",
        outcome.reason
    );
}

#[tokio::test]
async fn a_native_timeout_runs_on_the_managers_clock() {
    let timer = ManualTimer::new();
    let manager = HookManager::with_timer(Arc::new(timer.clone()));
    let started = Arc::new(AtomicUsize::new(0));
    let seen = started.clone();
    let clock = timer.clone();
    manager
        .register(
            HookEvent::PreToolUse,
            RegistrationKind::Decide,
            Handler::Lifecycle(Arc::new(move |_| {
                let seen = seen.clone();
                let clock = clock.clone();
                Box::pin(async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    protocore::exec::clock::sleep(&clock, Duration::from_secs(10)).await;
                    Ok(HostValue::new(HandlerAnswer::Nothing))
                })
            })),
            RegisterArgs {
                owner: "slow".into(),
                timeout_s: Some(Some(1.0)),
                ..RegisterArgs::default()
            },
        )
        .unwrap();
    let dispatch = tokio::spawn({
        let manager = manager.clone();
        async move {
            manager
                .dispatch(LifecycleContext::new(HookEvent::PreToolUse))
                .await
        }
    });
    while started.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    timer.advance(Duration::from_millis(999));
    tokio::task::yield_now().await;
    assert!(!dispatch.is_finished());
    timer.advance(Duration::from_millis(1));
    let outcome = dispatch.await.unwrap().unwrap();
    assert_eq!(outcome.reason, "slow: timed out");
}

#[tokio::test]
async fn a_next_that_reports_no_error_fails_as_a_runtime_error() {
    let manager = HookManager::new();
    let next: AroundNext = Arc::new(|ctx: LifecycleContext| {
        Box::pin(async move {
            Err(protocore::contracts::middleware::LifecycleFailure {
                owner: String::new(),
                point: ctx.point,
                kind: RegistrationKind::Around,
                error: "the work broke".into(),
                isolated: false,
            })
        })
    });
    let err = manager
        .around(LifecycleContext::new(HookEvent::ToolExecute), next)
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Exception(_)));
    assert_eq!(err.raised().class(), NEXT_FAILED[0]);
    assert_eq!(err.raised().message(), "the work broke");
    let ok: AroundNext = Arc::new(|_| Box::pin(async { Ok(Value::Null) }));
    let outcome = manager
        .around(LifecycleContext::new(HookEvent::ToolExecute), ok)
        .await
        .unwrap();
    assert!(outcome.allowed());
}

/// A handler that ran into a part of the wheel not built yet did not fail:
/// the `UnbuiltError` leaves `dispatch` and `around` as itself and is never
/// made a verdict, as a cancellation is not.
#[tokio::test]
async fn an_unbuilt_error_of_a_handler_is_not_made_a_verdict() {
    let unbuilt = || {
        protocore::runtime::query_engine::unbuilt_port_error("bridge", "a part a handler reached")
    };
    let manager = HookManager::new();
    manager
        .register(
            HookEvent::PreToolUse,
            RegistrationKind::Decide,
            Handler::Lifecycle(Arc::new(move |_| Box::pin(async move { Err(unbuilt()) }))),
            args("decide", 1),
        )
        .unwrap();
    manager
        .register(
            HookEvent::ToolExecute,
            RegistrationKind::Around,
            Handler::Around(Arc::new(move |_, _| {
                Box::pin(async move { Err(unbuilt()) })
            })),
            args("around", 1),
        )
        .unwrap();
    let err = manager
        .dispatch(LifecycleContext::new(HookEvent::PreToolUse))
        .await
        .unwrap_err();
    assert!(err.is_unbuilt(), "{err:?}");
    let ran = Arc::new(AtomicUsize::new(0));
    let counted = ran.clone();
    let next: AroundNext = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Value::Null) })
    });
    let err = manager
        .around(LifecycleContext::new(HookEvent::ToolExecute), next)
        .await
        .unwrap_err();
    assert!(err.is_unbuilt(), "{err:?}");
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    // Any other error of a handler still denies.
    let failing = HookManager::new();
    failing
        .register(
            HookEvent::PreToolUse,
            RegistrationKind::Decide,
            Handler::Lifecycle(Arc::new(|_| {
                Box::pin(async {
                    Err(PortError::exception(
                        ["builtins.ValueError", "builtins.Exception"],
                        "no",
                    ))
                })
            })),
            args("decide", 1),
        )
        .unwrap();
    let outcome = failing
        .dispatch(LifecycleContext::new(HookEvent::PreToolUse))
        .await
        .unwrap();
    assert_eq!(outcome.verdict, LifecycleVerdict::Deny);
}
