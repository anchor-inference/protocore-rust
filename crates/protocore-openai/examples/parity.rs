// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One scenario of the parity golden, run on the native provider.
//!
//! `parity --base-url URL SCENARIO.json` reads a scenario (`kind`, `spec`,
//! `request`, `schema`), runs it against the server at `URL` and prints one
//! JSON line: the deltas or the response, and the error, in the shape
//! `export/gate/native_provider/parity.py` reads the Python adapter's
//! outcome in.

use std::sync::Arc;
use std::time::Duration;

use protocore::contracts::llm::{LLMRequest, LLMResponse, LlmError, LlmErrorKind, ProviderDelta};
use protocore::exec::cancel::{CancelSignal, cancellable_task};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::llm::StreamItem;
use protocore::ports::{PortError, PortFuture, native, ready};
use protocore::providers::spend::{
    ModelPricing, SpendEnd, SpendEstimate, SpendRefused, SpendSettlement,
};
use protocore_openai::host::{self, callback};
use protocore_openai::provider::{
    CallbackFuture, FailureObservation, FailureObserver, Price, PricingLookup, ProviderError,
    ProviderOptions, ReserveError, SpendAdmission, UsageObservation, UsageObserver, llm_error_of,
};
use protocore_openai::{EndpointSpec, Host, OpenAiCompatProvider};
use serde_json::{Map, Value, json};

fn error_json(error: &LlmError) -> Value {
    let mut out = Map::new();
    out.insert("class".into(), json!(error.kind.class_name()));
    out.insert("message".into(), json!(error.message));
    out.insert("retryable".into(), json!(error.retryable));
    out.insert(
        "classified".into(),
        match &error.classified {
            Some(failure) => json!({
                "reason": failure.reason.as_str(),
                "retryable": failure.retryable,
                "should_fallback": failure.should_fallback,
                "retry_after_seconds": failure.retry_after_seconds,
                "provider_message": failure.provider_message,
            }),
            None => Value::Null,
        },
    );
    if error.kind == LlmErrorKind::ContextWindowExceeded {
        out.insert("context_window".into(), json!(error.context_window()));
        out.insert("input_tokens".into(), json!(error.input_tokens()));
        out.insert(
            "requested_output_tokens".into(),
            json!(error.requested_output_tokens()),
        );
    }
    Value::Object(out)
}

fn provider_error_json(error: &ProviderError) -> Value {
    match error {
        ProviderError::Llm(llm) => error_json(llm),
        ProviderError::Host(port) => port_error_json(port),
    }
}

fn port_error_json(error: &PortError) -> Value {
    match llm_error_of(error) {
        Some(llm) => error_json(llm),
        None => json!({
            "class": error.raised().class().rsplit('.').next().unwrap_or_default(),
            "message": error.raised().message(),
            "retryable": null,
            "classified": null,
        }),
    }
}

fn response_json(response: &LLMResponse) -> Value {
    let usage = &response.usage;
    json!({
        "text": response.message.text(),
        "stop_reason": response.stop_reason.as_str(),
        "usage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cache_read_tokens": usage.cache_read_tokens,
            "cache_read_input_tokens": usage.cache_read_input_tokens,
            "cache_creation_input_tokens": usage.cache_creation_input_tokens,
            "cached_tokens": usage.cached_tokens,
            "response_cost_usd": usage.response_cost_usd,
        },
    })
}

fn delta_json(delta: &ProviderDelta) -> Value {
    serde_json::to_value(delta).unwrap_or(Value::Null)
}

type Log = Arc<LevelLock<Vec<String>>>;

fn note(log: &Log, event: String) {
    log.with(|events| events.push(event));
}

fn exception(message: &str) -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        message,
    )
}

/// What a callback of the scenario does: `ok`, `raise`, `cancel` or `hang`.
fn behave(mode: &str) -> PortFuture<'static, ()> {
    let mode = mode.to_owned();
    native(async move {
        match mode.as_str() {
            "raise" => Err(exception("boom")),
            "cancel" => Err(PortError::cancelled()),
            "hang" => std::future::pending().await,
            _ => Ok(()),
        }
    })
}

fn mode_of(config: &Value, key: &str) -> String {
    config[key].as_str().unwrap_or("ok").to_owned()
}

struct Admission {
    log: Log,
    reserve: String,
    settle: String,
    release: String,
}

impl SpendAdmission for Admission {
    fn reserve(
        &self,
        _host: Host,
        estimate: SpendEstimate,
    ) -> CallbackFuture<'static, Option<String>, ReserveError> {
        note(
            &self.log,
            format!(
                "reserve {} {} p={} m={} c={}",
                estimate.model,
                estimate.purpose,
                estimate.prompt_tokens,
                estimate.max_output_tokens,
                estimate
                    .cost_usd
                    .map_or("None".to_owned(), |c| format!("{c:?}")),
            ),
        );
        let mode = self.reserve.clone();
        callback(async move {
            match mode.as_str() {
                "none" => Ok(None),
                "refuse" => Err(ReserveError::Refused(SpendRefused::new(
                    "daily cap",
                    Some(30.0),
                ))),
                "raise" => Err(ReserveError::Failed(exception("ledger down"))),
                "hang" => std::future::pending().await,
                _ => Ok(Some("res-1".to_owned())),
            }
        })
    }

    fn settle(
        &self,
        _host: Host,
        reservation: String,
        settlement: SpendSettlement,
    ) -> PortFuture<'static, ()> {
        note(
            &self.log,
            format!(
                "settle {reservation} complete={} cost={} in={} out={}",
                if settlement.complete { "True" } else { "False" },
                settlement
                    .cost_usd
                    .map_or("None".to_owned(), |c| format!("{c:?}")),
                settlement.usage.get("input_tokens").unwrap_or(&Value::Null),
                settlement
                    .usage
                    .get("output_tokens")
                    .unwrap_or(&Value::Null),
            ),
        );
        behave(&self.settle)
    }

    fn release(
        &self,
        _host: Host,
        reservation: String,
        outcome: SpendEnd,
        detail: String,
    ) -> PortFuture<'static, ()> {
        note(
            &self.log,
            format!("release {reservation} {} {detail}", outcome.as_str()),
        );
        behave(&self.release)
    }
}

fn usage_observer(log: &Log, mode: String) -> UsageObserver {
    let log = log.clone();
    Arc::new(move |_host, seen: UsageObservation| {
        note(
            &log,
            format!(
                "usage {} in={} out={}",
                seen.purpose.as_str(),
                seen.normalized.get("input_tokens").unwrap_or(&Value::Null),
                seen.normalized.get("output_tokens").unwrap_or(&Value::Null),
            ),
        );
        behave(&mode)
    })
}

fn failure_observer(log: &Log, mode: String) -> FailureObserver {
    let log = log.clone();
    Arc::new(move |_host, seen: FailureObservation| {
        note(
            &log,
            format!(
                "failure {} {} headers=[{}]",
                seen.status,
                seen.failure.as_ref().map_or("None", |f| f.reason.as_str()),
                seen.headers
                    .keys()
                    .map(|k| format!("'{k}'"))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        );
        behave(&mode)
    })
}

fn pricing(log: &Log, mode: String) -> PricingLookup {
    let log = log.clone();
    Arc::new(move |_host: &Host, model: &str| {
        note(&log, format!("pricing {model}"));
        match mode.as_str() {
            "raise" => ready(Err(PortError::exception(
                [
                    "builtins.KeyError",
                    "builtins.LookupError",
                    "builtins.Exception",
                ],
                // `str(KeyError(model))` is the repr of the key.
                format!("'{model}'"),
            ))),
            "none" => ready(Ok(None)),
            _ => {
                let price: Arc<dyn Price> = Arc::new(ModelPricing {
                    input: 1_000_000.0,
                    output: 2_000_000.0,
                    cached_input: None,
                    cache_write: None,
                    reasoning: None,
                });
                ready(Ok(Some(price)))
            }
        }
    })
}

/// A cancellation of the call after `after` seconds, delivered the way the
/// drive delivers `Task.cancel()`.
fn cancel_later(signal: &Arc<CancelSignal>, after: f64) {
    let signal = Arc::clone(signal);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs_f64(after)).await;
        signal.request();
    });
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mut base_url = String::new();
    let mut path = String::new();
    while let Some(arg) = args.next() {
        if arg == "--base-url" {
            base_url = args.next().unwrap_or_default();
        } else {
            path = arg;
        }
    }
    let scenario: Value = serde_json::from_slice(&std::fs::read(&path).expect("scenario file"))
        .expect("scenario json");
    let mut spec: EndpointSpec = serde_json::from_value(scenario["spec"].clone()).expect("a spec");
    spec.base_url = base_url;
    let request: LLMRequest =
        serde_json::from_value(scenario["request"].clone()).expect("a request");
    let config = &scenario["callbacks"];
    let log: Log = Arc::new(LevelLock::new(Level::Cell, Vec::new()));

    // The loader both sides use: the blob reference is the content.
    let loader: protocore_openai::wire::ImageLoader = Arc::new(|_host, blob_ref: String| {
        native(async move {
            if blob_ref.contains("missing") {
                return Err(PortError::exception(
                    [
                        "builtins.KeyError",
                        "builtins.LookupError",
                        "builtins.Exception",
                    ],
                    "no such blob",
                ));
            }
            Ok((blob_ref.into_bytes(), "image/png".to_owned()))
        })
    });
    let mut options = ProviderOptions {
        image_loader: Some(loader),
        ..ProviderOptions::default()
    };
    if let Some(admission) = config.get("admission") {
        options.admission = Some(Arc::new(Admission {
            log: log.clone(),
            reserve: mode_of(admission, "reserve"),
            settle: mode_of(admission, "settle"),
            release: mode_of(admission, "release"),
        }));
    }
    if let Some(mode) = config.get("on_usage").and_then(Value::as_str) {
        options.on_usage = Some(usage_observer(&log, mode.to_owned()));
    }
    if let Some(mode) = config.get("on_failure").and_then(Value::as_str) {
        options.on_failure = Some(failure_observer(&log, mode.to_owned()));
    }
    if let Some(mode) = config.get("pricing").and_then(Value::as_str) {
        options.pricing = Some(pricing(&log, mode.to_owned()));
    }
    let provider = match OpenAiCompatProvider::new(spec, options) {
        Ok(provider) => provider,
        Err(error) => {
            println!("{}", json!({"build_error": error.to_string()}));
            return;
        }
    };

    let cancel_after = config.get("cancel_after").and_then(Value::as_f64);
    let abandon = config
        .get("abandon_after_first")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let signal = Arc::new(CancelSignal::new());
    if let Some(after) = cancel_after {
        cancel_later(&signal, after);
    }
    let cancelled =
        || json!({"class": "CancelledError", "message": "", "retryable": null, "classified": null});
    let kind = scenario["kind"].as_str().unwrap_or("stream");
    let mut out = match kind {
        "stream" => {
            let mut stream = provider.stream(request);
            let mut deltas = Vec::new();
            let mut error = Value::Null;
            loop {
                let call = host::call(None, |host| {
                    let stream = &mut stream;
                    async move { stream.next_item(&host).await }
                });
                match cancellable_task(&signal, call).await {
                    Err(_) => {
                        error = cancelled();
                        break;
                    }
                    Ok(Ok(Some(StreamItem::Delta(delta)))) => {
                        deltas.push(delta_json(&delta));
                        if abandon {
                            break;
                        }
                    }
                    Ok(Ok(Some(StreamItem::Event(_)))) => {}
                    Ok(Ok(None)) => break,
                    Ok(Err(raised)) => {
                        error = port_error_json(&raised);
                        break;
                    }
                }
            }
            let closed = host::call(None, |host| {
                let stream = &mut stream;
                async move { stream.close(&host).await }
            });
            if let Ok(Err(raised)) = cancellable_task(&signal, closed).await
                && error.is_null()
            {
                error = port_error_json(&raised);
            }
            json!({"deltas": deltas, "error": error})
        }
        "text" | "structured" | "count" => {
            let schema = scenario["schema"].as_object().cloned().unwrap_or_default();
            let call = host::call(None, |host| {
                let provider = &provider;
                let request = &request;
                let schema = &schema;
                async move {
                    Ok::<Value, ProviderError>(match kind {
                        "text" => match provider.complete_text_in(&host, request).await {
                            Ok(response) => {
                                json!({"response": response_json(&response), "error": null})
                            }
                            Err(error) if error.is_cancelled() => return Err(error),
                            Err(error) => {
                                json!({"response": null, "error": provider_error_json(&error)})
                            }
                        },
                        "structured" => match provider
                            .complete_structured_in(&host, request, schema)
                            .await
                        {
                            Ok(response) => {
                                json!({"response": response_json(&response), "error": null})
                            }
                            Err(error) if error.is_cancelled() => return Err(error),
                            Err(error) => {
                                json!({"response": null, "error": provider_error_json(&error)})
                            }
                        },
                        _ => match provider.count_request_tokens_in(&host, request).await {
                            Ok(count) => json!({"count": count, "error": null}),
                            Err(error) if error.is_cancelled() => return Err(error),
                            Err(error) => {
                                json!({"count": null, "error": provider_error_json(&error)})
                            }
                        },
                    })
                }
            });
            match cancellable_task(&signal, call).await {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => {
                    json!({"response": null, "count": null, "error": provider_error_json(&error)})
                }
                Err(_) => json!({"response": null, "count": null, "error": cancelled()}),
            }
        }
        other => json!({"build_error": format!("unknown kind {other}")}),
    };
    // Release tasks a dropped call spawned.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let hooked = ["admission", "on_usage", "on_failure", "pricing"]
        .iter()
        .any(|key| config.get(*key).is_some());
    if hooked && let Value::Object(map) = &mut out {
        map.insert("callbacks".into(), json!(log.with(|events| events.clone())));
    }
    println!("{out}");
}
