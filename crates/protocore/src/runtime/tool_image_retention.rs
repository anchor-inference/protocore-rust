// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_image_retention.py @ 0e80b0c.
//!
//! Keep only the newest tool images in the request: the view handed to the
//! provider carries the newest `tool_result_image_keep` tool images, and the
//! older ones leave in whole batches of `tool_result_image_evict_batch`, the
//! oldest first, so the prompt prefix moves once per batch. Stateless: the
//! cut follows from how many images the view holds and nothing else.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{ContentBlock, Message, TOOL_IMAGES_ELIDED_METADATA_KEY};
use crate::ports::PortError;
use crate::runtime::result_eviction::{CloneWithout, CloneWithoutContent, Render};
use crate::runtime::token_counting::estimate_tokens;

/// The template of the elision line.
pub const TOOL_IMAGE_ELIDED_TEMPLATE: &str = "tool_image_elided";

/// The bundled template's words with the largest count a result can name
/// (`_PLACEHOLDER_PROBE`), for pricing the line without a provider.
const PLACEHOLDER_PROBE: (&str, &str) = (
    "[16 images this tool returned are no longer shown: only the newest ",
    " tool images stay in view. Call the tool again for a current one]",
);

/// `_PLACEHOLDER_PROBE`: the line priced in place of the template's, with
/// the template's own `{keep}` field left in.
pub fn placeholder_probe() -> String {
    format!("{}{{keep}}{}", PLACEHOLDER_PROBE.0, PLACEHOLDER_PROBE.1)
}

/// Python's `str()` of an optional int.
fn py_opt_int(value: Option<i64>) -> String {
    value.map_or_else(|| "None".to_string(), |v| v.to_string())
}

/// How many of a view's `total` tool images, the oldest, leave the request
/// (`evicted_image_count`): a whole number of batches.
pub fn evicted_image_count(total: i64, rc: &LoopConstants) -> i64 {
    let Some(keep) = rc.tool_result_image_keep else {
        return 0;
    };
    if total <= keep {
        return 0;
    }
    if keep == 0 {
        return total;
    }
    let batch = rc.tool_result_image_evict_batch.max(1);
    (total - keep).div_euclid(batch) * batch
}

/// For each result that loses images, how many of its oldest it loses,
/// keyed by (message index, block index), in transcript order (`_evictions`).
pub fn evictions<'a, I>(history: I, rc: &LoopConstants) -> Vec<((usize, usize), i64)>
where
    I: IntoIterator<Item = &'a Message>,
{
    let mut positions: Vec<(usize, usize, i64)> = Vec::new();
    for (message_index, message) in history.into_iter().enumerate() {
        for (block_index, block) in message.content_blocks.iter().enumerate() {
            if let ContentBlock::ToolResult(result) = block
                && !result.images.is_empty()
            {
                positions.push((message_index, block_index, result.images.len() as i64));
            }
        }
    }
    let total: i64 = positions.iter().map(|(_, _, count)| count).sum();
    let mut remaining = evicted_image_count(total, rc);
    let mut out = Vec::new();
    for (message_index, block_index, count) in positions {
        if remaining <= 0 {
            break;
        }
        let taken = count.min(remaining);
        out.push(((message_index, block_index), taken));
        remaining -= taken;
    }
    out
}

/// What the request saves over `history` by leaving its older tool images
/// out (`evicted_image_tokens`); zero over a view this policy already built.
pub fn evicted_image_tokens<'a, I>(history: I, rc: &LoopConstants) -> i64
where
    I: IntoIterator<Item = &'a Message>,
{
    let evictions = evictions(history, rc);
    if evictions.is_empty() {
        return 0;
    }
    let images: i64 = evictions.iter().map(|(_, taken)| taken).sum();
    let probe = format!(
        "{}{}{}",
        PLACEHOLDER_PROBE.0,
        py_opt_int(rc.tool_result_image_keep),
        PLACEHOLDER_PROBE.1
    );
    let line = estimate_tokens(&probe, rc);
    0.max(images * rc.token_count_image_tokens - evictions.len() as i64 * line)
}

/// The images to take out of each message of a view, computed once and
/// applied message by message ([`ImageRetentionPlan::apply`]).
pub struct ImageRetentionPlan {
    by_message: HashMap<usize, Vec<(usize, i64)>>,
    keep: Option<i64>,
}

impl ImageRetentionPlan {
    /// The plan for `history`; `None` when no image leaves.
    pub fn new<'a, I>(history: I, rc: &LoopConstants) -> Option<Self>
    where
        I: IntoIterator<Item = &'a Message>,
    {
        let evictions = evictions(history, rc);
        if evictions.is_empty() {
            return None;
        }
        let mut by_message: HashMap<usize, Vec<(usize, i64)>> = HashMap::new();
        for ((message_index, block_index), taken) in evictions {
            by_message
                .entry(message_index)
                .or_default()
                .push((block_index, taken));
        }
        Some(Self {
            by_message,
            keep: rc.tool_result_image_keep,
        })
    }

    /// Whether message `index` loses images, hashed into `state`.
    pub fn decision(&self, index: usize, state: &mut impl std::hash::Hasher) -> bool {
        use std::hash::Hash;
        match self.by_message.get(&index) {
            Some(blocks) => {
                blocks.hash(state);
                self.keep.hash(state);
                true
            }
            None => false,
        }
    }

    /// Message `index` of the view with its oldest images taken out, or
    /// `None` when it loses none.
    pub fn apply(
        &self,
        index: usize,
        message: &Message,
        render: &mut Render<'_>,
    ) -> Result<Option<Message>, PortError> {
        let Some(blocks) = self.by_message.get(&index) else {
            return Ok(None);
        };
        let mut new_blocks = Vec::with_capacity(message.content_blocks.len());
        let mut changed = false;
        for (block_index, block) in message.content_blocks.iter().enumerate() {
            let taken = blocks
                .iter()
                .find(|(b, _)| *b == block_index)
                .map_or(0, |(_, t)| *t);
            let ContentBlock::ToolResult(result) = block else {
                new_blocks.push(block.clone());
                continue;
            };
            if taken == 0 {
                new_blocks.push(block.clone());
                continue;
            }
            let mut context = Map::new();
            context.insert("count".into(), Value::from(taken));
            context.insert("keep".into(), self.keep.map_or(Value::Null, Value::from));
            let line = render(TOOL_IMAGE_ELIDED_TEMPLATE, &context)?;
            let mut metadata = result.metadata.clone();
            metadata.insert(
                TOOL_IMAGES_ELIDED_METADATA_KEY.to_string(),
                Value::from(taken),
            );
            let skip = usize::try_from(taken).unwrap_or(usize::MAX);
            let mut copy = result.clone_without_content();
            copy.content = if result.content.is_empty() {
                line
            } else {
                format!("{}\n{line}", result.content)
            };
            copy.images = result.images.iter().skip(skip).cloned().collect();
            copy.metadata = metadata;
            new_blocks.push(ContentBlock::ToolResult(copy));
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        let mut copy = message.clone_without_blocks();
        copy.content_blocks = new_blocks;
        Ok(Some(copy))
    }
}

/// `retain_recent_tool_images`: the view with all but the newest tool
/// images taken out; unchanged messages are shared.
pub fn retain_recent_tool_images(
    history: &[Arc<Message>],
    rc: &LoopConstants,
    render: &mut Render<'_>,
) -> Result<Vec<Arc<Message>>, PortError> {
    retain_recent_tool_images_in(history.to_vec(), rc, render)
}

/// [`retain_recent_tool_images`] over a view the caller hands over: the
/// messages rewritten are replaced where they stand, and a view with
/// nothing to take out comes back as it was given, not copied.
pub fn retain_recent_tool_images_in(
    mut view: Vec<Arc<Message>>,
    rc: &LoopConstants,
    render: &mut Render<'_>,
) -> Result<Vec<Arc<Message>>, PortError> {
    let Some(plan) = ImageRetentionPlan::new(view.iter().map(|m| m.as_ref()), rc) else {
        return Ok(view);
    };
    for (index, message) in view.iter_mut().enumerate() {
        if let Some(rewritten) = plan.apply(index, message, render)? {
            *message = Arc::new(rewritten);
        }
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_batches() {
        let mut rc = LoopConstants {
            tool_result_image_keep: Some(3),
            tool_result_image_evict_batch: 4,
            ..LoopConstants::default()
        };
        assert_eq!(evicted_image_count(3, &rc), 0);
        assert_eq!(evicted_image_count(6, &rc), 0);
        assert_eq!(evicted_image_count(7, &rc), 4);
        rc.tool_result_image_keep = Some(0);
        assert_eq!(evicted_image_count(5, &rc), 5);
        rc.tool_result_image_keep = None;
        assert_eq!(evicted_image_count(50, &rc), 0);
    }
}
