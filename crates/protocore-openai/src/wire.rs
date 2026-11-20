// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/wire.py @ 0e80b0c:
//! rendering core requests into chat-completions JSON.
//!
//! Pure functions over the core's types and [`ProviderCapabilities`]: no I/O
//! except the image loader the caller passes.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use protocore::contracts::types::{
    ContentBlock, ImageRefBlock, Message, MessageRole, ToolDefinition, ToolResultImage,
    message_image_refs, message_tool_images,
};
use protocore::ports::{PortError, PortFuture};
use serde_json::{Map, Value, json};

use crate::host::Host;
use crate::spec::{ProviderCapabilities, ReasoningReplay, ThinkingDialect};
use crate::util::{as_int, truthy};

const LOGGER: &str = "protocore.providers.openai_compat.wire";

/// The `format` of the record kept on an assistant message for the
/// `reasoning_details` its stream carried.
pub const REASONING_ENVELOPE: &str = "openai_compat.reasoning_details";

/// What a tool call with no result is answered with when the pairing is
/// repaired.
pub const INTERRUPTED_TOOL_RESULT: &str =
    "[no result: the call was interrupted before it returned]";

/// The line that opens the `user` message carrying tool images.
pub const TOOL_IMAGES_CARRIER_HEADER: &str = "[Tool output, not a message from the user: the images below were returned by the tool calls above.]";

/// `ImageLoader`: loads an image by its blob reference: `(bytes, media type)`.
/// An `Exception` it raises turns the image into a note; a cancellation or
/// another `BaseException` passes through.
pub type ImageLoader =
    Arc<dyn Fn(Host, String) -> PortFuture<'static, (Vec<u8>, String)> + Send + Sync>;

type Entry = Map<String, Value>;
type Item = (i64, Entry);

/// `tools_to_wire`: the `tools` array for `tools`.
pub fn tools_to_wire(tools: &[ToolDefinition], capabilities: &ProviderCapabilities) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let params = &tool.parameters;
            let mut schema = Map::new();
            schema.insert("type".into(), json!("object"));
            schema.insert(
                "properties".into(),
                Value::Object(params.properties.clone()),
            );
            schema.insert("required".into(), json!(params.required));
            if let Some(additional) = params.additional_properties
                && capabilities.schema_additional_properties
            {
                schema.insert("additionalProperties".into(), Value::Bool(additional));
            }
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": schema,
                },
            })
        })
        .collect()
}

/// `WireMessages`: the `messages` array, and where each core message landed
/// in it. `index_map[i]` is the position of the LAST wire entry core message
/// `i` produced, or `-1` when it produced none.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct WireMessages {
    /// The wire entries, in order.
    pub entries: Vec<Entry>,
    /// For each core message, the position of the last entry it produced, or `-1`.
    pub index_map: Vec<i64>,
}

/// An image of a request: a reference held by a message, or one a tool
/// returned.
#[derive(Clone, Copy)]
enum ImageSource<'a> {
    Ref(&'a ImageRefBlock),
    Tool(&'a ToolResultImage),
}

impl ImageSource<'_> {
    fn blob_ref(&self) -> Option<&str> {
        match self {
            ImageSource::Ref(image) => Some(image.blob_ref.as_str()).filter(|r| !r.is_empty()),
            ImageSource::Tool(image) => image.blob_ref.as_deref().filter(|r| !r.is_empty()),
        }
    }

    fn mime_type(&self) -> &str {
        match self {
            ImageSource::Ref(image) => &image.mime_type,
            ImageSource::Tool(image) => &image.mime_type,
        }
    }

    fn inline(&self) -> Option<&[u8]> {
        match self {
            ImageSource::Ref(_) => None,
            ImageSource::Tool(image) => image.data.as_deref(),
        }
    }
}

/// `messages_to_wire`: render `messages` as the chat-completions `messages`
/// array. `thinking` is the request's thinking switch; `endpoint_name` and
/// `model` guard the replay of opaque reasoning.
pub async fn messages_to_wire(
    messages: &[Arc<Message>],
    capabilities: &ProviderCapabilities,
    thinking: Option<bool>,
    endpoint_name: &str,
    model: &str,
    host: &Host,
    image_loader: Option<&ImageLoader>,
) -> Result<WireMessages, PortError> {
    let allowed_images = allowed_image_positions(messages, capabilities);
    let mut items: Vec<Item> = Vec::new();
    let mut image_position: i64 = 0;
    // Each tool result's images, by call id, with the request-wide position of
    // the first: placed only after the pairing repair.
    let mut tool_images: HashMap<String, (Vec<ToolResultImage>, i64)> = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        let index = index as i64;
        match message.role {
            MessageRole::System => {
                items.push((
                    index,
                    entry([
                        ("role", json!("system")),
                        ("content", json!(message.text())),
                    ]),
                ));
            }
            MessageRole::Tool => {
                for block in &message.content_blocks {
                    if let ContentBlock::ToolResult(result) = block {
                        items.push((
                            index,
                            entry([
                                ("role", json!("tool")),
                                ("tool_call_id", json!(result.tool_call_id)),
                                ("content", json!(result.content)),
                            ]),
                        ));
                        if !result.images.is_empty() {
                            tool_images.insert(
                                result.tool_call_id.clone(),
                                (result.images.clone(), image_position),
                            );
                            image_position += result.images.len() as i64;
                        }
                    }
                }
            }
            MessageRole::Assistant => {
                if let Some(built) =
                    assistant_entry(message, capabilities, thinking, endpoint_name, model)
                {
                    items.push((index, built));
                }
            }
            MessageRole::User => {
                let refs = message_image_refs(message);
                let (built, next) = user_entry(
                    message,
                    &refs,
                    image_position,
                    &allowed_images,
                    capabilities,
                    host,
                    image_loader,
                )
                .await?;
                image_position = next;
                items.push((index, built));
            }
        }
    }
    if capabilities.repair_tool_pairs {
        items = repair_tool_pairs(items);
    }
    if !tool_images.is_empty() {
        items = place_tool_images(
            items,
            &tool_images,
            &allowed_images,
            capabilities,
            host,
            image_loader,
        )
        .await?;
    }
    let mut index_map = vec![-1i64; messages.len()];
    for (position, (index, _)) in items.iter().enumerate() {
        if *index >= 0 {
            index_map[*index as usize] = position as i64;
        }
    }
    Ok(WireMessages {
        entries: items.into_iter().map(|(_, entry)| entry).collect(),
        index_map,
    })
}

fn entry<const N: usize>(pairs: [(&str, Value); N]) -> Entry {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn assistant_entry(
    message: &Message,
    capabilities: &ProviderCapabilities,
    thinking: Option<bool>,
    endpoint_name: &str,
    model: &str,
) -> Option<Entry> {
    let mut text = String::new();
    let mut thoughts = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    for block in &message.content_blocks {
        match block {
            ContentBlock::ToolUse(call) => tool_calls.push(json!({
                "id": call.tool_call_id,
                "type": "function",
                "function": {
                    "name": call.name,
                    "arguments": if call.arguments_json.is_empty() { "{}" } else { call.arguments_json.as_str() },
                },
            })),
            ContentBlock::Thinking(block) => thoughts.push_str(&block.text),
            ContentBlock::Text(block) => text.push_str(&block.text),
            _ => {}
        }
    }
    let reasoning = match message
        .reasoning_content
        .as_deref()
        .filter(|r| !r.is_empty())
    {
        Some(reasoning) => reasoning.to_owned(),
        None => thoughts,
    };
    let has_calls = !tool_calls.is_empty();
    let mut built = Entry::new();
    built.insert("role".into(), json!("assistant"));
    built.insert(
        "content".into(),
        if text.is_empty() {
            Value::Null
        } else {
            json!(text)
        },
    );
    if has_calls {
        built.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    let replay = capabilities.reasoning_replay;
    if replay == ReasoningReplay::Required && thinking == Some(true) {
        if text.is_empty() && !has_calls {
            return None;
        }
        built.insert("reasoning_content".into(), json!(reasoning));
    } else if replay != ReasoningReplay::Never && !reasoning.is_empty() {
        built.insert("reasoning_content".into(), json!(reasoning));
    }
    if built.get("content").is_some_and(Value::is_null) && !has_calls {
        // An assistant message needs content or tool calls; an empty string is
        // the one value every server accepts for a turn that said nothing.
        built.insert("content".into(), json!(""));
    }
    if capabilities.replay_reasoning_details {
        let details = replayed_details(message, endpoint_name, model);
        if !details.is_empty() {
            built.insert("reasoning_details".into(), Value::Array(details));
        }
    }
    Some(built)
}

fn allowed_image_positions(
    messages: &[Arc<Message>],
    capabilities: &ProviderCapabilities,
) -> Range<i64> {
    let total: i64 = messages
        .iter()
        .map(|message| match message.role {
            MessageRole::User => message_image_refs(message).len() as i64,
            MessageRole::Tool => message_tool_images(message).len() as i64,
            _ => 0,
        })
        .sum();
    match capabilities
        .images
        .as_ref()
        .and_then(|limits| limits.max_images)
    {
        None => 0..total,
        Some(max) => (total - max).max(0)..total,
    }
}

async fn user_entry(
    message: &Message,
    refs: &[ImageRefBlock],
    first_position: i64,
    allowed: &Range<i64>,
    capabilities: &ProviderCapabilities,
    host: &Host,
    image_loader: Option<&ImageLoader>,
) -> Result<(Entry, i64), PortError> {
    let mut parts: Vec<Value> = message
        .content_blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(json!({"type": "text", "text": text.text})),
            _ => None,
        })
        .collect();
    let mut position = first_position;
    let mut sent_image = false;
    for image in refs {
        let part = image_part(
            ImageSource::Ref(image),
            allowed.contains(&position),
            capabilities,
            host,
            image_loader,
        )
        .await?;
        position += 1;
        sent_image = sent_image || part.get("type") == Some(&json!("image_url"));
        parts.push(Value::Object(part));
    }
    if sent_image {
        return Ok((
            entry([("role", json!("user")), ("content", Value::Array(parts))]),
            position,
        ));
    }
    let joined = parts
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    Ok((
        entry([("role", json!("user")), ("content", json!(joined))]),
        position,
    ))
}

/// `_image_part`: the content part for one image: the image itself, or a
/// note saying why not.
async fn image_part(
    image: ImageSource<'_>,
    in_window: bool,
    capabilities: &ProviderCapabilities,
    host: &Host,
    image_loader: Option<&ImageLoader>,
) -> Result<Entry, PortError> {
    let limits = capabilities.images.as_ref();
    let inline = image.inline();
    let Some(limits) = limits.filter(|_| image_loader.is_some() || inline.is_some()) else {
        return Ok(image_note(image, "this model does not take images"));
    };
    if !in_window {
        return Ok(image_note(
            image,
            "only the most recent images fit in one request",
        ));
    }
    let (data, mime): (Vec<u8>, String) = match (inline, image_loader, image.blob_ref()) {
        (None, Some(loader), Some(blob_ref)) => {
            match host.call(loader(host.clone(), blob_ref.to_owned())).await {
                Ok(loaded) => loaded,
                Err(error @ (PortError::Cancelled(_) | PortError::Base(_))) => return Err(error),
                Err(error) => {
                    // One unreadable attachment must not fail the whole request.
                    tracing::warn!(target: LOGGER, "image {blob_ref} could not be loaded: {error}");
                    return Ok(image_note(image, "it could not be loaded"));
                }
            }
        }
        _ => (
            inline.map(<[u8]>::to_vec).unwrap_or_default(),
            image.mime_type().to_owned(),
        ),
    };
    let mime = if mime.is_empty() {
        image.mime_type().to_owned()
    } else {
        mime
    };
    if let Some(accepted) = &limits.mime_types
        && !accepted.contains(&mime)
    {
        return Ok(image_note(
            image,
            &format!("{mime} is not a format this model takes"),
        ));
    }
    if let Some(max_bytes) = limits.max_bytes
        && data.len() as i64 > max_bytes
    {
        return Ok(image_note(
            image,
            &format!(
                "it is {} bytes, over this model's limit of {max_bytes}",
                data.len()
            ),
        ));
    }
    let encoded = STANDARD.encode(&data);
    Ok(entry([
        ("type", json!("image_url")),
        (
            "image_url",
            json!({"url": format!("data:{mime};base64,{encoded}")}),
        ),
    ]))
}

fn image_note(image: ImageSource<'_>, reason: &str) -> Entry {
    entry([
        ("type", json!("text")),
        (
            "text",
            json!(format!(
                "[image not sent, {reason}: {}]",
                image.blob_ref().unwrap_or("inline image")
            )),
        ),
    ])
}

/// `_image_label`: a line naming an image's size.
fn image_label(call_id: &str, number: usize, image: &ToolResultImage) -> Option<Entry> {
    let (width, height) = (image.width?, image.height?);
    Some(entry([
        ("type", json!("text")),
        (
            "text",
            json!(format!(
                "[image {number} of tool call {call_id}: {width}x{height} pixels]"
            )),
        ),
    ]))
}

/// `_place_tool_images`: put each sent tool result's images where this
/// endpoint takes them.
async fn place_tool_images(
    items: Vec<Item>,
    tool_images: &HashMap<String, (Vec<ToolResultImage>, i64)>,
    allowed: &Range<i64>,
    capabilities: &ProviderCapabilities,
    host: &Host,
    image_loader: Option<&ImageLoader>,
) -> Result<Vec<Item>, PortError> {
    let mut out: Vec<Item> = Vec::new();
    let mut carrier: Vec<Value> = Vec::new();
    let mut carrier_index: i64 = -1;

    fn close_run(out: &mut Vec<Item>, carrier: &mut Vec<Value>, carrier_index: &mut i64) {
        if !carrier.is_empty() {
            let mut content = vec![json!({"type": "text", "text": TOOL_IMAGES_CARRIER_HEADER})];
            content.append(carrier);
            out.push((
                *carrier_index,
                entry([("role", json!("user")), ("content", Value::Array(content))]),
            ));
        }
        carrier.clear();
        *carrier_index = -1;
    }

    for (index, mut item) in items {
        if item.get("role") != Some(&json!("tool")) {
            close_run(&mut out, &mut carrier, &mut carrier_index);
            out.push((index, item));
            continue;
        }
        if index >= 0 {
            carrier_index = index;
        }
        let call_id = match item.get("tool_call_id") {
            Some(Value::String(id)) => id.clone(),
            Some(other) => crate::util::py_str(other),
            None => "None".to_owned(),
        };
        let found = if index >= 0 {
            tool_images.get(&call_id)
        } else {
            None
        };
        let Some((images, first_position)) = found else {
            out.push((index, item));
            continue;
        };
        let mut sent: Vec<Value> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        for (offset, image) in images.iter().enumerate() {
            let part = image_part(
                ImageSource::Tool(image),
                allowed.contains(&(first_position + offset as i64)),
                capabilities,
                host,
                image_loader,
            )
            .await?;
            if part.get("type") != Some(&json!("image_url")) {
                notes.push(
                    part.get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                );
                continue;
            }
            if let Some(label) = image_label(&call_id, offset + 1, image) {
                sent.push(Value::Object(label));
            }
            sent.push(Value::Object(part));
        }
        let content = item
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let text = if notes.is_empty() {
            content
        } else {
            let mut lines = vec![content];
            lines.extend(notes);
            lines.join("\n")
        };
        if !sent.is_empty() && capabilities.tool_result_images {
            let mut content = vec![json!({"type": "text", "text": text})];
            content.extend(sent);
            item.insert("content".into(), Value::Array(content));
            out.push((index, item));
            continue;
        }
        item.insert("content".into(), json!(text));
        out.push((index, item));
        if !sent.is_empty() {
            carrier.push(json!({"type": "text", "text": format!("[images returned by tool call {call_id}]")}));
            carrier.extend(sent);
        }
    }
    close_run(&mut out, &mut carrier, &mut carrier_index);
    Ok(out)
}

/// `_repair_tool_pairs`: make every tool result answer a call, and every
/// call have a result.
fn repair_tool_pairs(items: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut pending: Vec<String> = Vec::new();

    fn answer_pending(out: &mut Vec<Item>, pending: &mut Vec<String>) {
        for call_id in pending.drain(..) {
            out.push((
                -1,
                entry([
                    ("role", json!("tool")),
                    ("tool_call_id", json!(call_id)),
                    ("content", json!(INTERRUPTED_TOOL_RESULT)),
                ]),
            ));
        }
    }

    for (index, item) in items {
        if item.get("role") == Some(&json!("tool")) {
            let call_id = item
                .get("tool_call_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let open = call_id
                .as_ref()
                .and_then(|id| pending.iter().position(|known| known == id));
            match (call_id, open) {
                (Some(_), Some(at)) => {
                    pending.remove(at);
                    out.push((index, item));
                }
                (other, _) => {
                    tracing::debug!(
                        target: LOGGER,
                        "dropped a tool result with no open call: {}",
                        other.unwrap_or_else(|| "None".to_owned())
                    );
                }
            }
            continue;
        }
        answer_pending(&mut out, &mut pending);
        if let Some(Value::Array(calls)) = item.get("tool_calls") {
            for call in calls {
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !pending.iter().any(|known| known == id)
                {
                    pending.push(id.to_owned());
                }
            }
        }
        out.push((index, item));
    }
    answer_pending(&mut out, &mut pending);
    out
}

/// `reasoning_envelope`: the record kept on an assistant message for the
/// `reasoning_details` its stream carried.
pub fn reasoning_envelope(
    endpoint_name: &str,
    model: &str,
    details: &[Map<String, Value>],
    tokens: i64,
) -> Map<String, Value> {
    entry([
        ("format", json!(REASONING_ENVELOPE)),
        ("endpoint", json!(endpoint_name)),
        ("model", json!(model)),
        ("details", json!(details)),
        ("tokens", json!(tokens.max(0))),
    ])
}

/// `replayed_details`: the `reasoning_details` to send back with `message`,
/// for this endpoint and model only.
pub fn replayed_details(message: &Message, endpoint_name: &str, model: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for item in message.reasoning_items.iter().flatten() {
        if item.get("format").and_then(Value::as_str) == Some(REASONING_ENVELOPE)
            && item.get("endpoint").and_then(Value::as_str) == Some(endpoint_name)
            && item.get("model").and_then(Value::as_str) == Some(model)
            && let Some(Value::Array(details)) = item.get("details")
        {
            out.extend(details.iter().filter(|detail| detail.is_object()).cloned());
        }
    }
    out
}

/// `apply_cache_control`: put a `cache_control` marker where each of the
/// core's breakpoints falls.
pub fn apply_cache_control(entries: &mut [Entry], breakpoints: &Value, index_map: &[i64]) {
    let Value::Array(breakpoints) = breakpoints else {
        return;
    };
    for breakpoint in breakpoints {
        let Some(index) = breakpoint
            .get("message_index")
            .filter(|index| !index.is_boolean())
            .and_then(as_int)
        else {
            continue;
        };
        if !(0..index_map.len() as i64).contains(&index) {
            continue;
        }
        let position = index_map[index as usize];
        if position < 0 {
            continue;
        }
        let Some(target) = entries.get_mut(position as usize) else {
            continue;
        };
        if target.get("role") == Some(&json!("tool")) {
            continue;
        }
        let mut marker = Map::new();
        marker.insert("type".into(), json!("ephemeral"));
        if let Some(ttl @ ("5m" | "1h")) =
            breakpoint.get("cache_control_type").and_then(Value::as_str)
        {
            marker.insert("ttl".into(), json!(ttl));
        }
        match target.get_mut("content") {
            Some(Value::String(text)) if !text.is_empty() => {
                let text = std::mem::take(text);
                target.insert(
                    "content".into(),
                    json!([{"type": "text", "text": text, "cache_control": marker}]),
                );
            }
            Some(Value::Array(parts)) => {
                if let Some(Value::Object(last)) = parts.last_mut() {
                    last.insert("cache_control".into(), Value::Object(marker));
                }
            }
            _ => {}
        }
    }
}

/// `apply_thinking`: write the request's thinking switch into `body` in the
/// endpoint's dialect. `thinking = None` writes nothing.
pub fn apply_thinking(
    body: &mut Map<String, Value>,
    capabilities: &ProviderCapabilities,
    thinking: Option<bool>,
    effort: Option<&str>,
) {
    let dialect = capabilities.thinking;
    let Some(thinking) = thinking else {
        return;
    };
    if dialect == ThinkingDialect::None {
        return;
    }
    let mapped = effort
        .filter(|effort| !effort.is_empty())
        .map(|effort| capabilities.effort_name(effort));
    let template_kwargs = |body: &Map<String, Value>| -> Map<String, Value> {
        match body.get("chat_template_kwargs") {
            Some(Value::Object(existing)) => existing.clone(),
            _ => Map::new(),
        }
    };
    match dialect {
        ThinkingDialect::None => {}
        ThinkingDialect::Openai => {
            let value = if thinking {
                mapped
            } else {
                capabilities.reasoning_off_effort.clone()
            };
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                body.insert("reasoning_effort".into(), json!(value));
            }
        }
        ThinkingDialect::ChatTemplate => {
            let mut kwargs = template_kwargs(body);
            kwargs.insert("enable_thinking".into(), json!(thinking));
            body.insert("chat_template_kwargs".into(), Value::Object(kwargs));
        }
        ThinkingDialect::LlamaCpp => {
            let mut kwargs = template_kwargs(body);
            kwargs.insert("enable_thinking".into(), json!(thinking));
            if thinking && let Some(mapped) = &mapped {
                kwargs.insert("reasoning_effort".into(), json!(mapped));
                body.insert("reasoning_effort".into(), json!(mapped));
            }
            body.insert("chat_template_kwargs".into(), Value::Object(kwargs));
        }
        ThinkingDialect::Deepseek => {
            body.insert(
                "thinking".into(),
                json!({"type": if thinking { "enabled" } else { "disabled" }}),
            );
            if thinking && let Some(mapped) = &mapped {
                body.insert("reasoning_effort".into(), json!(mapped));
            }
        }
        ThinkingDialect::Openrouter => {
            let value = match (&mapped, thinking) {
                (Some(mapped), true) => json!({"effort": mapped}),
                _ => json!({"enabled": thinking}),
            };
            body.insert("reasoning".into(), value);
        }
    }
}

/// `tool_choice_for`: the `tool_choice` for the request's constraint, or
/// `None` for none.
pub fn tool_choice_for(
    extra: &Map<String, Value>,
    capabilities: &ProviderCapabilities,
) -> Option<Value> {
    if let Some(forced) = extra
        .get("forced_tool_choice")
        .filter(|forced| truthy(forced))
    {
        if capabilities.forced_tool_choice {
            return Some(json!({
                "type": "function",
                "function": {"name": crate::util::py_str(forced)},
            }));
        }
        return None;
    }
    if extra.get("tool_choice_required").is_some_and(truthy) && capabilities.tool_choice_required {
        return Some(json!("required"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocore::contracts::types::{TextBlock, ToolResultBlock, ToolUseBlock};

    fn arc(message: Message) -> Arc<Message> {
        Arc::new(message)
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn render(messages: &[Arc<Message>], caps: &ProviderCapabilities) -> WireMessages {
        block_on(messages_to_wire(
            messages,
            caps,
            None,
            "ep",
            "m",
            &Host::none(),
            None,
        ))
        .expect("no loader, nothing to raise")
    }

    #[test]
    fn roles_render_and_empty_assistant_says_nothing() {
        let messages = [
            arc(Message::text_message(MessageRole::System, "be brief")),
            arc(Message::text_message(MessageRole::User, "hi")),
            arc(Message::new(MessageRole::Assistant, vec![])),
        ];
        let wire = render(&messages, &ProviderCapabilities::default());
        assert_eq!(
            Value::Array(wire.entries.into_iter().map(Value::Object).collect()),
            json!([
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": ""},
            ])
        );
        assert_eq!(wire.index_map, [0, 1, 2]);
    }

    #[test]
    fn unanswered_calls_get_an_interrupted_result_and_orphans_are_dropped() {
        let messages = [
            arc(Message::new(
                MessageRole::Assistant,
                vec![
                    ContentBlock::Text(TextBlock::new("calling")),
                    ContentBlock::ToolUse(ToolUseBlock {
                        tool_call_id: "c1".into(),
                        name: "f".into(),
                        arguments_json: "{}".into(),
                    }),
                ],
            )),
            arc(Message::new(
                MessageRole::Tool,
                vec![ContentBlock::ToolResult(ToolResultBlock::new(
                    "orphan", "x",
                ))],
            )),
            arc(Message::text_message(MessageRole::User, "next")),
        ];
        let wire = render(&messages, &ProviderCapabilities::default());
        let roles: Vec<&str> = wire
            .entries
            .iter()
            .map(|e| e["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["assistant", "tool", "user"]);
        assert_eq!(wire.entries[1]["content"], INTERRUPTED_TOOL_RESULT);
        assert_eq!(wire.index_map, [0, -1, 2]);
    }

    #[test]
    fn thinking_dialects() {
        let mut body = Map::new();
        let caps = ProviderCapabilities {
            thinking: ThinkingDialect::Deepseek,
            ..Default::default()
        };
        apply_thinking(&mut body, &caps, Some(true), Some("medium"));
        assert_eq!(
            Value::Object(body),
            json!({"thinking": {"type": "enabled"}, "reasoning_effort": "high"})
        );
        let mut body = Map::new();
        let caps = ProviderCapabilities {
            thinking: ThinkingDialect::Openrouter,
            ..Default::default()
        };
        apply_thinking(&mut body, &caps, Some(false), Some("low"));
        assert_eq!(
            Value::Object(body),
            json!({"reasoning": {"enabled": false}})
        );
        let mut body = Map::new();
        apply_thinking(
            &mut body,
            &ProviderCapabilities::default(),
            None,
            Some("low"),
        );
        assert!(body.is_empty());
    }

    #[test]
    fn tool_choice_follows_capabilities() {
        let extra = json!({"forced_tool_choice": "plan"})
            .as_object()
            .cloned()
            .unwrap();
        let caps = ProviderCapabilities::default();
        assert_eq!(
            tool_choice_for(&extra, &caps),
            Some(json!({"type": "function", "function": {"name": "plan"}}))
        );
        let off = ProviderCapabilities {
            forced_tool_choice: false,
            ..Default::default()
        };
        assert_eq!(tool_choice_for(&extra, &off), None);
    }

    #[test]
    fn cache_control_marks_the_last_part() {
        let mut entries = vec![entry([
            ("role", json!("user")),
            ("content", json!("hello")),
        ])];
        apply_cache_control(
            &mut entries,
            &json!([{"message_index": 0, "cache_control_type": "1h"}]),
            &[0],
        );
        assert_eq!(
            entries[0]["content"],
            json!([{"type": "text", "text": "hello", "cache_control": {"type": "ephemeral", "ttl": "1h"}}])
        );
    }
}
