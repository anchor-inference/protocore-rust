// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Content blocks and [`Message`] (protocore/contracts/types.py @ 5e0f073).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::de::Error as _;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use super::lax;
use super::{
    BlockVisibility, COMPACTION_LEDGER_METADATA_KEY, COMPACTION_SUMMARY_METADATA_KEY,
    ContentBlockKind, ContractModel, IMAGE_REFS_METADATA_KEY, MAX_INLINE_TOOL_IMAGE_BYTES,
    MessageOrigin, MessageRole, ORIGIN_METADATA_KEY, SYNTHETIC_RECOVERY_METADATA_KEY, Timestamp,
    reject_runaway_nesting, synthetic_recovery_origin,
};
use crate::constants::MAX_TOOL_CALL_ARGUMENT_BYTES;

/// The media type a block or image has when none is named.
pub const DEFAULT_IMAGE_MIME_TYPE: &str = "image/png";
/// The prefix every tool-result image's media type has.
const IMAGE_MIME_PREFIX: &str = "image/";

fn default_mime() -> String {
    DEFAULT_IMAGE_MIME_TYPE.to_owned()
}

/// A field `kind: Literal[ContentBlockKind.x] = x`: absent or exactly `x`.
fn check_kind(map: &Map<String, Value>, expected: ContentBlockKind) -> Result<(), String> {
    match map.get("kind") {
        None => Ok(()),
        Some(Value::String(kind)) if kind == expected.as_str() => Ok(()),
        Some(_) => Err(format!("kind: Input should be '{}'", expected.as_str())),
    }
}

/// Plain text content block.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct TextBlock {
    /// The text.
    pub text: String,
    /// Where the block belongs in a reader's prose stream; left out of the
    /// dump when it is the default `public`.
    pub visibility: BlockVisibility,
}

impl TextBlock {
    /// A text block of `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            visibility: BlockVisibility::Public,
        }
    }
}

impl Serialize for TextBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let public = self.visibility == BlockVisibility::Public;
        let mut map = serializer.serialize_struct("TextBlock", if public { 2 } else { 3 })?;
        map.serialize_field("kind", ContentBlockKind::Text.as_str())?;
        map.serialize_field("text", &self.text)?;
        if !public {
            map.serialize_field("visibility", &self.visibility)?;
        }
        map.end()
    }
}

#[derive(Deserialize)]
struct TextBlockWire {
    text: String,
    #[serde(default = "public")]
    visibility: BlockVisibility,
}

fn public() -> BlockVisibility {
    BlockVisibility::Public
}

impl<'de> Deserialize<'de> for TextBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Map::deserialize(deserializer)?;
        check_kind(&map, ContentBlockKind::Text).map_err(D::Error::custom)?;
        let wire: TextBlockWire =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self {
            text: wire.text,
            visibility: wire.visibility,
        })
    }
}

impl ContractModel for TextBlock {}

/// Model "thinking" reasoning - usually stripped before persistence.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThinkingBlock {
    /// The reasoning text.
    pub text: String,
}

impl Serialize for ThinkingBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("ThinkingBlock", 2)?;
        map.serialize_field("kind", ContentBlockKind::Thinking.as_str())?;
        map.serialize_field("text", &self.text)?;
        map.end()
    }
}

#[derive(Deserialize)]
struct ThinkingBlockWire {
    text: String,
}

impl<'de> Deserialize<'de> for ThinkingBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Map::deserialize(deserializer)?;
        check_kind(&map, ContentBlockKind::Thinking).map_err(D::Error::custom)?;
        let wire: ThinkingBlockWire =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self { text: wire.text })
    }
}

impl ContractModel for ThinkingBlock {}

/// Image reference - the content lives in the blob store.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageRefBlock {
    /// Where the image is stored.
    pub blob_ref: String,
    /// The image's media type.
    pub mime_type: String,
}

impl Serialize for ImageRefBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("ImageRefBlock", 3)?;
        map.serialize_field("kind", ContentBlockKind::ImageRef.as_str())?;
        map.serialize_field("blob_ref", &self.blob_ref)?;
        map.serialize_field("mime_type", &self.mime_type)?;
        map.end()
    }
}

#[derive(Deserialize)]
struct ImageRefBlockWire {
    blob_ref: String,
    #[serde(default = "default_mime")]
    mime_type: String,
}

impl<'de> Deserialize<'de> for ImageRefBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Map::deserialize(deserializer)?;
        check_kind(&map, ContentBlockKind::ImageRef).map_err(D::Error::custom)?;
        let wire: ImageRefBlockWire =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self {
            blob_ref: wire.blob_ref,
            mime_type: wire.mime_type,
        })
    }
}

impl ContractModel for ImageRefBlock {}

/// One image a tool handed back for the model to look at: stored
/// (`blob_ref`) or inline (`data`, base64 in JSON), never both.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResultImage {
    /// Where the bytes are kept, as a key in the run's blob store.
    pub blob_ref: Option<String>,
    /// The bytes themselves, while nothing has stored them. Base64 in JSON.
    pub data: Option<Vec<u8>>,
    /// The image's media type.
    pub mime_type: String,
    /// The image's width in pixels, when the tool knows it.
    pub width: Option<i64>,
    /// The image's height in pixels, when the tool knows it.
    pub height: Option<i64>,
    /// What else a reader of the image needs: the geometry a computer-use tool took it under (the
    /// display it shows, the scale from screen to image pixels, the origin of a cropped region), a
    /// caption. Never sent to the model as such; an adapter may say part of it in words.
    pub metadata: Map<String, Value>,
}

impl Serialize for ToolResultImage {
    /// Leaves out what is unset, and writes inline bytes as base64.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("ToolResultImage", 6)?;
        if let Some(blob_ref) = &self.blob_ref {
            map.serialize_field("blob_ref", blob_ref)?;
        }
        if let Some(data) = &self.data {
            map.serialize_field("data", &BASE64.encode(data))?;
        }
        map.serialize_field("mime_type", &self.mime_type)?;
        if let Some(width) = self.width {
            map.serialize_field("width", &width)?;
        }
        if let Some(height) = self.height {
            map.serialize_field("height", &height)?;
        }
        if !self.metadata.is_empty() {
            map.serialize_field("metadata", &self.metadata)?;
        }
        map.end()
    }
}

#[derive(Deserialize)]
struct ToolResultImageWire {
    #[serde(default)]
    blob_ref: Option<String>,
    #[serde(default)]
    data: Option<String>,
    #[serde(default = "default_mime")]
    mime_type: String,
    #[serde(default, deserialize_with = "lax::opt_int")]
    width: Option<i64>,
    #[serde(default, deserialize_with = "lax::opt_int")]
    height: Option<i64>,
    #[serde(default)]
    metadata: Map<String, Value>,
}

impl<'de> Deserialize<'de> for ToolResultImage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = ToolResultImageWire::deserialize(deserializer)?;
        let data = match wire.data {
            None => None,
            Some(text) => Some(
                BASE64
                    .decode(text.as_bytes())
                    .map_err(|_| D::Error::custom("ToolResultImage.data text must be base64"))?,
            ),
        };
        Ok(Self {
            blob_ref: wire.blob_ref,
            data,
            mime_type: wire.mime_type,
            width: wire.width,
            height: wire.height,
            metadata: wire.metadata,
        })
    }
}

impl ToolResultImage {
    /// A stored image.
    pub fn stored(blob_ref: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self {
            blob_ref: Some(blob_ref.into()),
            data: None,
            mime_type: mime_type.into(),
            width: None,
            height: None,
            metadata: Map::new(),
        }
    }

    /// An inline image.
    pub fn inline(data: Vec<u8>, mime_type: impl Into<String>) -> Self {
        Self {
            blob_ref: None,
            data: Some(data),
            mime_type: mime_type.into(),
            width: None,
            height: None,
            metadata: Map::new(),
        }
    }

    /// The image as an event names it: by reference, never by its bytes.
    pub fn event_entry(&self) -> Map<String, Value> {
        let mut entry = Map::new();
        entry.insert("mime_type".into(), Value::String(self.mime_type.clone()));
        match &self.blob_ref {
            Some(blob_ref) => {
                entry.insert("blob_ref".into(), Value::String(blob_ref.clone()));
            }
            None => {
                entry.insert("inline".into(), Value::Bool(true));
                entry.insert(
                    "byte_size".into(),
                    Value::from(self.data.as_ref().map_or(0, Vec::len)),
                );
            }
        }
        if let Some(width) = self.width {
            entry.insert("width".into(), Value::from(width));
        }
        if let Some(height) = self.height {
            entry.insert("height".into(), Value::from(height));
        }
        if !self.metadata.is_empty() {
            entry.insert("metadata".into(), Value::Object(self.metadata.clone()));
        }
        entry
    }
}

impl ContractModel for ToolResultImage {
    fn validate(&self) -> Result<(), String> {
        for (name, value) in [("width", self.width), ("height", self.height)] {
            if value.is_some_and(|value| value < 1) {
                return Err(format!(
                    "{name}: Input should be greater than or equal to 1"
                ));
            }
        }
        check_image_media_type(&self.mime_type)?;
        reject_runaway_nesting(&self.metadata, "ToolResultImage.metadata")?;
        if self.blob_ref.is_none() == self.data.is_none() {
            return Err("a ToolResultImage carries exactly one of blob_ref and data".into());
        }
        if self.blob_ref.as_deref() == Some("") {
            return Err("ToolResultImage.blob_ref must not be empty".into());
        }
        if let Some(data) = &self.data {
            if data.is_empty() {
                return Err("ToolResultImage.data must not be empty".into());
            }
            if data.len() > MAX_INLINE_TOOL_IMAGE_BYTES {
                return Err(format!(
                    "an inline tool image exceeds {MAX_INLINE_TOOL_IMAGE_BYTES} bytes; store it and pass blob_ref"
                ));
            }
        }
        Ok(())
    }
}

/// `ToolResultImage._image_media_type`: an image type only.
pub fn check_image_media_type(mime_type: &str) -> Result<(), String> {
    if !mime_type.starts_with(IMAGE_MIME_PREFIX) {
        return Err(format!(
            "ToolResultImage.mime_type must be an image type, got {}",
            crate::prompts::value::py_repr(&minijinja::Value::from(mime_type))
                .unwrap_or_else(|_| format!("{mime_type:?}"))
        ));
    }
    Ok(())
}

/// `ToolUseBlock._cap_arguments`: the arguments' UTF-8 size is capped.
pub fn cap_tool_call_arguments(arguments_json: &str) -> Result<(), String> {
    if arguments_json.len() > MAX_TOOL_CALL_ARGUMENT_BYTES {
        return Err(format!(
            "tool-call arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"
        ));
    }
    Ok(())
}

fn cap_tool_images(images: &[ToolResultImage], field: &str) -> Result<(), String> {
    super::cap_tool_image_count(images.len(), field)?;
    images.iter().try_for_each(ContractModel::validate)
}

/// Assistant-emitted tool invocation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolUseBlock {
    /// The call's id, which its result quotes.
    pub tool_call_id: String,
    /// The tool called.
    pub name: String,
    /// The call's arguments as the JSON text the model wrote.
    pub arguments_json: String,
}

impl Serialize for ToolUseBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("ToolUseBlock", 4)?;
        map.serialize_field("kind", ContentBlockKind::ToolUse.as_str())?;
        map.serialize_field("tool_call_id", &self.tool_call_id)?;
        map.serialize_field("name", &self.name)?;
        map.serialize_field("arguments_json", &self.arguments_json)?;
        map.end()
    }
}

#[derive(Deserialize)]
struct ToolUseBlockWire {
    tool_call_id: String,
    name: String,
    arguments_json: String,
}

impl<'de> Deserialize<'de> for ToolUseBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Map::deserialize(deserializer)?;
        check_kind(&map, ContentBlockKind::ToolUse).map_err(D::Error::custom)?;
        let wire: ToolUseBlockWire =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self {
            tool_call_id: wire.tool_call_id,
            name: wire.name,
            arguments_json: wire.arguments_json,
        })
    }
}

impl ContractModel for ToolUseBlock {
    fn validate(&self) -> Result<(), String> {
        cap_tool_call_arguments(&self.arguments_json)
    }
}

/// The model projection of one tool result, as it sits in the transcript.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ToolResultBlock {
    /// The call this result answers.
    pub tool_call_id: String,
    /// The text the model reads. A projection — shrinkable, and shrunk.
    pub content: String,
    /// Whether the tool failed.
    pub is_error: bool,
    /// What the runtime and the host note on the result.
    pub metadata: Map<String, Value>,
    /// Where the full canonical value is kept, when it is kept anywhere.
    pub canonical_ref: Option<String>,
    /// The value `content` is a projection of, while it is nowhere else.
    pub canonical_content: Option<String>,
    /// The workspace path this result describes, when it describes one.
    pub path: Option<String>,
    /// Left out of the dump when empty.
    pub images: Vec<ToolResultImage>,
}

impl ToolResultBlock {
    /// A successful result of `tool_call_id` with `content` and nothing else.
    pub fn new(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
            is_error: false,
            metadata: Map::new(),
            canonical_ref: None,
            canonical_content: None,
            path: None,
            images: Vec::new(),
        }
    }
}

impl Serialize for ToolResultBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("ToolResultBlock", 9)?;
        map.serialize_field("kind", ContentBlockKind::ToolResult.as_str())?;
        map.serialize_field("tool_call_id", &self.tool_call_id)?;
        map.serialize_field("content", &self.content)?;
        map.serialize_field("is_error", &self.is_error)?;
        map.serialize_field("metadata", &self.metadata)?;
        map.serialize_field("canonical_ref", &self.canonical_ref)?;
        map.serialize_field("canonical_content", &self.canonical_content)?;
        map.serialize_field("path", &self.path)?;
        if !self.images.is_empty() {
            map.serialize_field("images", &self.images)?;
        }
        map.end()
    }
}

#[derive(Deserialize)]
struct ToolResultBlockWire {
    tool_call_id: String,
    content: String,
    #[serde(default, deserialize_with = "lax::boolean")]
    is_error: bool,
    #[serde(default)]
    metadata: Map<String, Value>,
    #[serde(default)]
    canonical_ref: Option<String>,
    #[serde(default)]
    canonical_content: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    images: Vec<ToolResultImage>,
}

impl<'de> Deserialize<'de> for ToolResultBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Map::deserialize(deserializer)?;
        check_kind(&map, ContentBlockKind::ToolResult).map_err(D::Error::custom)?;
        let wire: ToolResultBlockWire =
            serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self {
            tool_call_id: wire.tool_call_id,
            content: wire.content,
            is_error: wire.is_error,
            metadata: wire.metadata,
            canonical_ref: wire.canonical_ref,
            canonical_content: wire.canonical_content,
            path: wire.path,
            images: wire.images,
        })
    }
}

impl ContractModel for ToolResultBlock {
    fn validate(&self) -> Result<(), String> {
        reject_runaway_nesting(&self.metadata, "ToolResultBlock.metadata")?;
        cap_tool_images(&self.images, "ToolResultBlock.images")
    }
}

/// One content block of a message (`ContentBlock`, a plain union).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ContentBlock {
    /// Text.
    Text(TextBlock),
    /// The model's reasoning.
    Thinking(ThinkingBlock),
    /// A stored image.
    ImageRef(ImageRefBlock),
    /// A tool call.
    ToolUse(ToolUseBlock),
    /// A tool result.
    ToolResult(ToolResultBlock),
}

impl ContentBlock {
    /// The block's kind.
    pub fn kind(&self) -> ContentBlockKind {
        match self {
            Self::Text(_) => ContentBlockKind::Text,
            Self::Thinking(_) => ContentBlockKind::Thinking,
            Self::ImageRef(_) => ContentBlockKind::ImageRef,
            Self::ToolUse(_) => ContentBlockKind::ToolUse,
            Self::ToolResult(_) => ContentBlockKind::ToolResult,
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Text(block) => block.validate(),
            Self::Thinking(block) => block.validate(),
            Self::ImageRef(block) => block.validate(),
            Self::ToolUse(block) => block.validate(),
            Self::ToolResult(block) => block.validate(),
        }
    }
}

impl Serialize for ContentBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(block) => block.serialize(serializer),
            Self::Thinking(block) => block.serialize(serializer),
            Self::ImageRef(block) => block.serialize(serializer),
            Self::ToolUse(block) => block.serialize(serializer),
            Self::ToolResult(block) => block.serialize(serializer),
        }
    }
}

/// The declared fields of each block model, in union order.
const BLOCK_FIELDS: [&[&str]; 5] = [
    &["kind", "text", "visibility"],
    &["kind", "text"],
    &["kind", "blob_ref", "mime_type"],
    &["kind", "tool_call_id", "name", "arguments_json"],
    &[
        "kind",
        "tool_call_id",
        "content",
        "is_error",
        "metadata",
        "canonical_ref",
        "canonical_content",
        "path",
        "images",
    ],
];

impl<'de> Deserialize<'de> for ContentBlock {
    /// Pydantic's smart union: every member that validates is a candidate,
    /// the one with the most fields set from the input wins, and a tie goes
    /// to the earliest member. The `kind` literal makes the choice for any
    /// input that names its kind.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(map) = &value else {
            return Err(D::Error::custom(
                "content block: Input should be a valid dictionary or instance",
            ));
        };
        // Every member pins its `kind` with a literal, so only the member
        // the input names can validate it: read that one alone, and try them
        // all only to report why none fits.
        let named = match map.get("kind") {
            Some(Value::String(kind)) => match kind.as_str() {
                "text" => from_block_value::<TextBlock>(&value).map(Self::Text).ok(),
                "thinking" => from_block_value::<ThinkingBlock>(&value)
                    .map(Self::Thinking)
                    .ok(),
                "image_ref" => from_block_value::<ImageRefBlock>(&value)
                    .map(Self::ImageRef)
                    .ok(),
                "tool_use" => from_block_value::<ToolUseBlock>(&value)
                    .map(Self::ToolUse)
                    .ok(),
                "tool_result" => from_block_value::<ToolResultBlock>(&value)
                    .map(Self::ToolResult)
                    .ok(),
                _ => None,
            },
            _ => None,
        };
        if let Some(block) = named {
            return Ok(block);
        }
        let attempts: [Result<ContentBlock, String>; 5] = [
            from_block_value::<TextBlock>(&value).map(Self::Text),
            from_block_value::<ThinkingBlock>(&value).map(Self::Thinking),
            from_block_value::<ImageRefBlock>(&value).map(Self::ImageRef),
            from_block_value::<ToolUseBlock>(&value).map(Self::ToolUse),
            from_block_value::<ToolResultBlock>(&value).map(Self::ToolResult),
        ];
        let mut best: Option<(usize, ContentBlock)> = None;
        let mut errors = Vec::new();
        for (fields, attempt) in BLOCK_FIELDS.iter().zip(attempts) {
            match attempt {
                Ok(block) => {
                    let set = fields
                        .iter()
                        .filter(|field| map.contains_key(**field))
                        .count();
                    if best.as_ref().is_none_or(|(best_set, _)| set > *best_set) {
                        best = Some((set, block));
                    }
                }
                Err(error) => errors.push(error),
            }
        }
        best.map(|(_, block)| block)
            .ok_or_else(|| D::Error::custom(format!("content block: {}", errors.join("; "))))
    }
}

fn from_block_value<T: ContractModel>(value: &Value) -> Result<T, String> {
    T::from_json(value.clone())
}

/// A single conversation turn.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Who wrote the message.
    pub role: MessageRole,
    /// The blocks that make up this message, held as an immutable sequence.
    pub content_blocks: Vec<ContentBlock>,
    /// Persisted chain-of-thought for thinking-capable providers.
    pub reasoning_content: Option<String>,
    /// Opaque reasoning records of an assistant message; an empty list is
    /// stored as `None`, and `None` is left out of the dump.
    pub reasoning_items: Option<Vec<Map<String, Value>>>,
    /// When it was made.
    pub created_at: Timestamp,
    /// Out-of-band per-turn annotations that are NOT sent to the model.
    pub metadata: Map<String, Value>,
}

impl Message {
    /// A message of `role` with the given blocks, created now.
    pub fn new(role: MessageRole, content_blocks: Vec<ContentBlock>) -> Self {
        Self {
            role,
            content_blocks,
            reasoning_content: None,
            reasoning_items: None,
            created_at: Timestamp::now_utc(),
            metadata: Map::new(),
        }
    }

    /// A message of `role` carrying one text block.
    pub fn text_message(role: MessageRole, text: impl Into<String>) -> Self {
        Self::new(role, vec![ContentBlock::Text(TextBlock::new(text))])
    }

    /// Whose message this is: the conversation's, compaction's, or the
    /// loop's own scaffolding (a computed field, part of the dump).
    pub fn origin(&self) -> MessageOrigin {
        let metadata = &self.metadata;
        if metadata.get(COMPACTION_SUMMARY_METADATA_KEY) == Some(&Value::Bool(true))
            || metadata
                .get(COMPACTION_LEDGER_METADATA_KEY)
                .is_some_and(|value| !value.is_null())
        {
            return MessageOrigin::Compaction;
        }
        if let Some(Value::String(declared)) = metadata.get(ORIGIN_METADATA_KEY)
            && let Ok(origin) = declared.parse::<MessageOrigin>()
        {
            return origin;
        }
        synthetic_recovery_origin(metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY))
    }

    /// The text blocks joined (thinking and tool blocks skipped).
    pub fn text(&self) -> String {
        self.content_blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect()
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("Message", 7)?;
        map.serialize_field("role", &self.role)?;
        map.serialize_field("content_blocks", &self.content_blocks)?;
        map.serialize_field("reasoning_content", &self.reasoning_content)?;
        if let Some(items) = &self.reasoning_items {
            map.serialize_field("reasoning_items", items)?;
        }
        map.serialize_field("created_at", &self.created_at)?;
        map.serialize_field("metadata", &self.metadata)?;
        map.serialize_field("origin", &self.origin())?;
        map.end()
    }
}

#[derive(Deserialize)]
struct MessageWire {
    role: MessageRole,
    #[serde(default)]
    content_blocks: Vec<ContentBlock>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning_items: Option<Vec<Map<String, Value>>>,
    #[serde(default = "Timestamp::now_utc")]
    created_at: Timestamp,
    #[serde(default)]
    metadata: Map<String, Value>,
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = MessageWire::deserialize(deserializer)?;
        Ok(Self {
            role: wire.role,
            content_blocks: wire.content_blocks,
            reasoning_content: wire.reasoning_content,
            reasoning_items: wire.reasoning_items.filter(|items| !items.is_empty()),
            created_at: wire.created_at,
            metadata: wire.metadata,
        })
    }
}

impl ContractModel for Message {
    fn validate(&self) -> Result<(), String> {
        self.content_blocks
            .iter()
            .try_for_each(ContentBlock::validate)?;
        reject_runaway_nesting(&self.metadata, "Message.metadata")?;
        if matches!(self.role, MessageRole::System | MessageRole::User)
            && self.content_blocks.len() > 1
        {
            return Err(format!(
                "role={} permits at most one content block",
                self.role
            ));
        }
        if self.reasoning_content.is_some() && self.role != MessageRole::Assistant {
            return Err(format!(
                "reasoning_content is only valid on assistant messages, got role={}",
                self.role
            ));
        }
        if self
            .reasoning_items
            .as_ref()
            .is_some_and(|items| !items.is_empty())
            && self.role != MessageRole::Assistant
        {
            return Err(format!(
                "reasoning_items are only valid on assistant messages, got role={}",
                self.role
            ));
        }
        Ok(())
    }
}

/// Every image `message` carries, in order: its blocks, then the entries of
/// its [`IMAGE_REFS_METADATA_KEY`] list that read as an image block.
pub fn message_image_refs(message: &Message) -> Vec<ImageRefBlock> {
    let mut images: Vec<ImageRefBlock> = message
        .content_blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ImageRef(image) => Some(image.clone()),
            _ => None,
        })
        .collect();
    if let Some(Value::Array(entries)) = message.metadata.get(IMAGE_REFS_METADATA_KEY) {
        images.extend(
            entries
                .iter()
                .filter(|entry| entry.is_object())
                .filter_map(|entry| ImageRefBlock::from_json(entry.clone()).ok()),
        );
    }
    images
}

/// Every image the tool results of `message` carry, in order.
pub fn message_tool_images(message: &Message) -> Vec<ToolResultImage> {
    message
        .content_blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult(result) => Some(result.images.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect()
}
