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

use protocore::contracts::llm::{LLMRequest, LLMResponse, LlmError, LlmErrorKind, ProviderDelta};
use protocore::ports::llm::StreamItem;
use protocore::ports::{PortError, native};
use protocore_openai::Host;
use protocore_openai::provider::{ProviderError, ProviderOptions, llm_error_of};
use protocore_openai::{EndpointSpec, OpenAiCompatProvider};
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
        out.insert("context_window".into(), json!(error.context_window));
        out.insert("input_tokens".into(), json!(error.input_tokens));
        out.insert(
            "requested_output_tokens".into(),
            json!(error.requested_output_tokens),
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
        None => json!({"class": error.raised().class(), "message": error.to_string()}),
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
    let options = ProviderOptions {
        image_loader: Some(loader),
        ..ProviderOptions::default()
    };
    let provider = match OpenAiCompatProvider::new(spec, options) {
        Ok(provider) => provider,
        Err(error) => {
            println!("{}", json!({"build_error": error.to_string()}));
            return;
        }
    };

    let host = Host::none();
    let kind = scenario["kind"].as_str().unwrap_or("stream");
    let out = match kind {
        "stream" => {
            let mut stream = provider.stream(request);
            let mut deltas = Vec::new();
            let mut error = Value::Null;
            loop {
                match stream.next_item(&host).await {
                    Ok(Some(StreamItem::Delta(delta))) => deltas.push(delta_json(&delta)),
                    Ok(Some(StreamItem::Event(_))) => {}
                    Ok(None) => break,
                    Err(raised) => {
                        error = port_error_json(&raised);
                        break;
                    }
                }
            }
            let _ = stream.close(&host).await;
            json!({"deltas": deltas, "error": error})
        }
        "text" => match provider.complete_text_async(&request).await {
            Ok(response) => json!({"response": response_json(&response), "error": null}),
            Err(error) => json!({"response": null, "error": provider_error_json(&error)}),
        },
        "structured" => {
            let schema = scenario["schema"].as_object().cloned().unwrap_or_default();
            match provider.complete_structured_async(&request, &schema).await {
                Ok(response) => json!({"response": response_json(&response), "error": null}),
                Err(error) => json!({"response": null, "error": provider_error_json(&error)}),
            }
        }
        "count" => match provider.count_request_tokens_async(&request).await {
            Ok(count) => json!({"count": count, "error": null}),
            Err(error) => json!({"count": null, "error": provider_error_json(&error)}),
        },
        other => json!({"build_error": format!("unknown kind {other}")}),
    };
    println!("{out}");
}
