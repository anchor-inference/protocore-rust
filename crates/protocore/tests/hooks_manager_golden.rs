// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lifecycle registry against the scenarios the pinned reference played
//! (`export/gate/golden/hooks.jsonl`, written by
//! `export/gate/golden_cases/hooks.py`). Every handler is a native one that
//! follows the scenario's script; the trace it leaves and the outcome (or the
//! error) must be the pin's: priority and registration order, scope, the
//! failure policy of every kind, unreadable answers, the transform chain,
//! timeouts, cancellation that is never a verdict, and the `around` chain -
//! order, short circuit, `next` awaited twice, a failing or cancelled work.

use std::sync::Arc;
use std::time::Duration;

use protocore::contracts::middleware::{
    LifecycleContext, LifecycleDecision, LifecycleScope, RegistrationKind,
};
use protocore::contracts::types::HookEvent;
use protocore::exec::lock::{Level, LevelLock};
use protocore::hooks::HookManager;
use protocore::hooks::manager::{HandlerAnswer, capture_next_error, raise_through_next};
use protocore::ports::hooks::{AroundNext, Handler, RegisterArgs};
use protocore::ports::{CANCELLED_ERROR, HostValue, PortError, Raised};
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!("../../../export/gate/golden/hooks.jsonl");

type Trace = Arc<LevelLock<Vec<String>>>;

fn error(class: &str) -> PortError {
    let message = "boom";
    match class {
        "RuntimeError" => PortError::exception(
            [
                "builtins.RuntimeError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            message,
        ),
        "ValueError" => PortError::exception(
            [
                "builtins.ValueError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            message,
        ),
        "KeyboardInterrupt" => PortError::Base(Raised::new(
            ["builtins.KeyboardInterrupt", "builtins.BaseException"],
            message,
        )),
        "CancelledError" => {
            PortError::Cancelled(Raised::new(CANCELLED_ERROR.iter().copied(), message))
        }
        other => panic!("no error class {other}"),
    }
}

fn short(err: &PortError) -> String {
    err.raised()
        .class()
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_string()
}

fn answer(spec: &Value) -> HandlerAnswer {
    let Some(spec) = spec.as_object() else {
        return HandlerAnswer::Nothing;
    };
    let (tag, body) = spec.iter().next().expect("a tagged value");
    match tag.as_str() {
        "decision" => HandlerAnswer::Decision(
            serde_json::from_value::<LifecycleDecision>(body.clone()).expect("a decision"),
        ),
        "verdict" => HandlerAnswer::Verdict(body.as_str().unwrap().parse().expect("a verdict")),
        "str" => HandlerAnswer::Text {
            value: body.as_str().unwrap().into(),
            type_name: "str".into(),
        },
        "int" => HandlerAnswer::Other {
            type_name: "int".into(),
        },
        "map" => HandlerAnswer::Mapping {
            map: body.as_object().unwrap().clone(),
            type_name: "dict".into(),
        },
        other => panic!("no value tag {other}"),
    }
}

/// What the reference's `json.dumps(payload, sort_keys=True)` writes.
fn py_json(payload: &Map<String, Value>) -> String {
    let mut sorted: Vec<(&String, &Value)> = payload.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let parts: Vec<String> = sorted
        .into_iter()
        .map(|(k, v)| format!("{}: {}", Value::String(k.clone()), py_value(v)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

fn py_value(v: &Value) -> String {
    match v {
        Value::Object(m) => py_json(m),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_value).collect::<Vec<_>>().join(", ")
        ),
        other => other.to_string(),
    }
}

async fn play(
    owner: String,
    script: Vec<Value>,
    trace: Trace,
    ctx: LifecycleContext,
    next: Option<AroundNext>,
) -> Result<HostValue, PortError> {
    let mut i = 0;
    while i < script.len() {
        let step = script[i].as_array().unwrap().clone();
        i += 1;
        match step[0].as_str().unwrap() {
            "record" => {
                let line = format!("{owner}:{}", py_json(&ctx.payload));
                trace.with(|t| t.push(line));
            }
            "sleep" => tokio::time::sleep(Duration::from_secs_f64(step[1].as_f64().unwrap())).await,
            "next" => {
                let passed = match step.get(1) {
                    Some(payload) => ctx.with_payload(payload.as_object().unwrap().clone()),
                    None => ctx.clone(),
                };
                let next = next.as_ref().expect("an around handler");
                match capture_next_error(next(passed)).await {
                    Ok(out) => trace.with(|t| {
                        t.push(format!(
                            "{owner}:next->{}",
                            out["verdict"].as_str().unwrap()
                        ))
                    }),
                    Err((_, err)) => {
                        let err = err.expect("the error behind next");
                        trace.with(|t| t.push(format!("{owner}:next!{}", short(&err))));
                        if script.get(i).and_then(|s| s[0].as_str()) == Some("swallow") {
                            i += 1;
                            continue;
                        }
                        return Err(err);
                    }
                }
            }
            "return" => return Ok(HostValue::new(answer(&step[1]))),
            "raise" => return Err(error(step[1].as_str().unwrap())),
            other => panic!("no step {other}"),
        }
    }
    Ok(HostValue::new(HandlerAnswer::Nothing))
}

fn handler(owner: &str, script: &[Value], trace: &Trace, around: bool) -> Handler {
    let (owner, script, trace) = (owner.to_string(), script.to_vec(), trace.clone());
    if around {
        Handler::Around(Arc::new(move |ctx, next| {
            Box::pin(play(
                owner.clone(),
                script.clone(),
                trace.clone(),
                ctx,
                Some(next),
            ))
        }))
    } else {
        Handler::Lifecycle(Arc::new(move |ctx| {
            Box::pin(play(
                owner.clone(),
                script.clone(),
                trace.clone(),
                ctx,
                None,
            ))
        }))
    }
}

fn work(script: &[Value], trace: &Trace) -> AroundNext {
    let (script, trace) = (script.to_vec(), trace.clone());
    Arc::new(move |ctx: LifecycleContext| {
        let (script, trace) = (script.clone(), trace.clone());
        Box::pin(async move {
            let point = ctx.point;
            match play("work".into(), script, trace, ctx, None).await {
                Ok(_) => Ok(Value::Null),
                Err(err) => Err(raise_through_next(point, err)),
            }
        })
    })
}

#[tokio::test(start_paused = true)]
async fn every_scenario_plays_as_the_pin_played_it() {
    let mut played = 0;
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["case"].as_str().unwrap();
        let manager = HookManager::new();
        let trace: Trace = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
        for reg in case["registrations"].as_array().unwrap() {
            let kind: RegistrationKind = reg["kind"].as_str().unwrap().parse().unwrap();
            let scope = reg
                .get("scope")
                .filter(|s| !s.is_null())
                .map(|s| serde_json::from_value::<LifecycleScope>(s.clone()).unwrap());
            manager
                .register(
                    reg["point"].as_str().unwrap().parse::<HookEvent>().unwrap(),
                    kind,
                    handler(
                        reg["owner"].as_str().unwrap(),
                        reg["script"].as_array().unwrap(),
                        &trace,
                        kind == RegistrationKind::Around,
                    ),
                    RegisterArgs {
                        owner: reg["owner"].as_str().unwrap().into(),
                        scope,
                        priority: reg.get("priority").and_then(Value::as_i64),
                        timeout_s: Some(reg.get("timeout_s").and_then(Value::as_f64)),
                    },
                )
                .unwrap();
        }
        let ctx: LifecycleContext = serde_json::from_value(case["context"].clone()).unwrap();
        let outcome = if case["op"] == "dispatch" {
            manager.dispatch(ctx).await
        } else {
            manager
                .around(ctx, work(case["work"].as_array().unwrap(), &trace))
                .await
        };
        let result = match outcome {
            Ok(outcome) => serde_json::to_value(&outcome).unwrap(),
            Err(err) => json!({ "raised": short(&err) }),
        };
        assert_eq!(result, case["result"], "{name}: outcome");
        assert_eq!(
            json!(trace.with(|t| t.clone())),
            case["trace"],
            "{name}: trace"
        );
        played += 1;
    }
    assert_eq!(played, 53);
}
