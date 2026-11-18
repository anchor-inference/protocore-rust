// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A turn with a tool, from Rust.
//!
//! The host registers a tool of its own (`Weather`, which implements the
//! `Tool` port), and the model - here the scripted provider of the test
//! support, which answers from a queue - first calls the tool and then
//! answers with the result in front of it. The engine runs the tool round
//! between the two requests: it invokes the tool, puts the result after the
//! call in the history and asks the model again.
//!
//!     cargo run -p protocore --example tool_turn

mod common;

use std::sync::Arc;

use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolDefinition, ToolResult,
};
use protocore::ports::contract::ToolContext;
use protocore::ports::tools::{Tool, ToolRegistry as _};
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Map, Value, json};

/// The host's tool: the weather of a city, from a table.
struct Weather;

impl Tool for Weather {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Weather".into())
    }

    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        let definition = json!({
            "name": "Weather",
            "description": "The weather in a city today.",
            "parameters": {
                "type": "object",
                "properties": {"city": {"type": "string", "description": "The city's name."}},
                "required": ["city"],
            },
        });
        serde_json::from_value(definition)
            .map_err(|error| PortError::exception(["builtins.ValueError"], error.to_string()))
    }

    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        // The engine names the call the result answers in the context.
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|value| value.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let city = arguments
            .get("city")
            .and_then(Value::as_str)
            .unwrap_or("nowhere");
        let report = match city {
            "Lisbon" => "sunny, 24 C",
            "Oslo" => "snow, -3 C",
            _ => "unknown",
        };
        ready(Ok(ToolResult::new(call_id, format!("{city}: {report}"))))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // The model's two replies, in order: a call of the tool, then the answer.
    let llm = InMemoryLLMProvider::new();
    let arguments = json!({"city": "Lisbon"});
    llm.queue_tool_call_response(
        "call-1",
        "Weather",
        arguments.as_object(),
        "Let me look that up.",
        0,
    );
    llm.queue_response("It is sunny in Lisbon, 24 C.", StopReason::EndTurn, 0, 0);

    let tools = common::tools();
    let engine = common::engine("run-1", Arc::new(llm.clone()), tools.clone());
    tools
        .register(&common::outside_a_turn(&engine), Arc::new(Weather))
        .expect("the tool registers");

    let question = Message::text_message(MessageRole::User, "What is the weather in Lisbon?");
    let events = common::run_turn(&engine, Some(question))
        .await
        .expect("the turn ends normally");

    println!("events of the turn:");
    common::print_events(&events);
    println!("history:");
    let history = engine.history();
    for message in history.iter() {
        let tools_used: Vec<String> = message
            .content_blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse(call) => {
                    Some(format!("calls {}({})", call.name, call.arguments_json))
                }
                ContentBlock::ToolResult(result) => Some(format!("result {:?}", result.content)),
                _ => None,
            })
            .collect();
        println!(
            "  {:<9} {:?} {}",
            message.role.as_str(),
            message.text(),
            tools_used.join(", ")
        );
    }
    println!(
        "the model was asked {} times; the engine is {}",
        llm.call_count(),
        engine.state().as_str()
    );
    assert_eq!(
        llm.call_count(),
        2,
        "one request before the tool round and one after it"
    );
    assert_eq!(history.len(), 4, "question, call, result, answer");
}
