// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of the seeded-turn re-mask of
//! protocore/runtime/context/compaction.py @ d17adf3 (`RemaskResult`,
//! `_masked_form`, `is_seeded_full`, `remask_surplus_tokens`,
//! `remask_seeded_turns`).
//!
//! A session seed carries its newest earlier turns uncut so that a follow-up
//! can read them, and tags every message of them with the form the next seed
//! would carry it in ([`SESSION_SEED_MASKED_FORM_METADATA_KEY`]). When a
//! run's own work needs room, those turns give way before anything of the
//! run's: a tagged message is replaced by exactly that form (or removed,
//! when the masked turn leaves it out).
//!
//! A message without the tag pays one look at its metadata: an empty map
//! answers at once, and a lookup of the key otherwise.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{ContractModel, Message, SESSION_SEED_MASKED_FORM_METADATA_KEY};
use crate::ports::{PortError, Raised};

use super::estimate::{estimate_message_tokens, estimate_message_tokens_uncached, py_round};

/// What [`remask_seeded_turns`] did (`RemaskResult`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemaskResult {
    /// Tokens the re-mask freed.
    pub tokens_freed: i64,
    /// Messages deleted (a masked turn leaves out a message that is only
    /// reasoning); every one of them lies before the run's own messages.
    pub messages_removed: i64,
    /// Seeded messages still in their full form (the target was met first).
    pub tagged_left: i64,
    /// Seeded messages replaced with their masked form or removed.
    pub messages_modified: i64,
}

/// A masked form that does not validate as a `Message`: the text of the
/// error `Message.model_validate` raises for it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
#[non_exhaustive]
pub struct MaskedFormError {
    /// The validation failure.
    pub message: String,
    /// The object `model_validate` was handed: the form's message with the
    /// original's `created_at` and metadata (without the tag).
    pub document: Value,
}

/// The class chain of `pydantic.ValidationError`, which `model_validate`
/// raises.
pub const VALIDATION_ERROR: [&str; 4] = [
    "pydantic_core._pydantic_core.ValidationError",
    "builtins.ValueError",
    "builtins.Exception",
    "builtins.BaseException",
];

impl MaskedFormError {
    /// The error as the exception the reference raises: a
    /// `ValidationError`, with this value attached as its native reading
    /// ([`Raised::native`]) so a binding can raise the model's own error.
    pub fn into_port_error(self) -> PortError {
        let message = self.message.clone();
        PortError::Exception(Raised::new(VALIDATION_ERROR, message).with_native(Arc::new(self)))
    }

    /// The masked-form error a port error carries, if it is one.
    pub fn of(error: &PortError) -> Option<&MaskedFormError> {
        error.raised().native()?.downcast_ref::<MaskedFormError>()
    }
}

/// Whether `message` belongs to a seed's unmasked newest turn and can still
/// be re-masked (`is_seeded_full`): its metadata holds the tag as an object.
#[inline]
pub fn is_seeded_full(message: &Message) -> bool {
    !message.metadata.is_empty()
        && matches!(
            message.metadata.get(SESSION_SEED_MASKED_FORM_METADATA_KEY),
            Some(Value::Object(_))
        )
}

/// `message`'s metadata without the tag.
fn untagged_metadata(message: &Message) -> Map<String, Value> {
    message
        .metadata
        .iter()
        .filter(|(key, _)| key.as_str() != SESSION_SEED_MASKED_FORM_METADATA_KEY)
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The form a seed tagged `message` with; `None` when that form leaves it
/// out (`_masked_form`). A tag that is not an object, or whose `message` is
/// not one, leaves the message as it is, without the tag.
pub fn masked_form(message: &Message) -> Result<Option<Message>, MaskedFormError> {
    let form = message.metadata.get(SESSION_SEED_MASKED_FORM_METADATA_KEY);
    // The metadata without the tag is made only on a path that keeps it: a
    // form that drops the message needs none.
    let keep = || {
        let mut copy = message.clone();
        copy.metadata = untagged_metadata(message);
        copy
    };
    let Some(Value::Object(form)) = form else {
        return Ok(Some(keep()));
    };
    if form.get("drop") == Some(&Value::Bool(true)) {
        return Ok(None);
    }
    let Some(Value::Object(dumped)) = form.get("message") else {
        return Ok(Some(keep()));
    };
    let mut document = dumped.clone();
    document.insert(
        "created_at".into(),
        serde_json::to_value(message.created_at).unwrap_or(Value::Null),
    );
    document.insert("metadata".into(), Value::Object(untagged_metadata(message)));
    let document = Value::Object(document);
    match Message::from_json(document.clone()) {
        Ok(mut masked) => {
            // The original's own timestamp, not its JSON round trip.
            masked.created_at = message.created_at;
            Ok(Some(masked))
        }
        Err(message) => Err(MaskedFormError { message, document }),
    }
}

/// What re-masking every seeded full message would free, without doing it
/// (`remask_surplus_tokens`).
pub fn remask_surplus_tokens<'a, I>(history: I, rc: &LoopConstants) -> Result<i64, MaskedFormError>
where
    I: IntoIterator<Item = &'a Arc<Message>>,
{
    let mut surplus = 0i64;
    for message in history {
        if !is_seeded_full(message) {
            continue;
        }
        // The masked form lives only for this sum: estimated without the
        // process-wide estimator, which would keep an entry for it in place
        // of one of a message that stays in a history.
        let masked = masked_form(message)?;
        surplus += estimate_message_tokens(message, rc)
            - masked.map_or(0, |m| {
                py_round(
                    estimate_message_tokens_uncached(&m, rc) as f64 * rc.token_estimate_calibration,
                )
            });
    }
    Ok(surplus.max(0))
}

/// Put the masked form of seeded full turns in place, the first thing
/// compaction gives up (`remask_seeded_turns`).
///
/// Oldest first, and only until `free_target_tokens` are freed (all of them
/// when `None`): a follow-up about the previous turn's detail keeps it when
/// a little room is enough. Rewrites `history` in place. A form that does
/// not validate ends the call with the messages before it already replaced,
/// as the reference's loop leaves them when `model_validate` raises.
pub fn remask_seeded_turns(
    history: &mut Vec<Arc<Message>>,
    rc: &LoopConstants,
    free_target_tokens: Option<i64>,
) -> Result<RemaskResult, MaskedFormError> {
    let mut freed = 0i64;
    let mut removed = 0i64;
    let mut modified = 0i64;
    let mut index = 0usize;
    while index < history.len() {
        if let Some(target) = free_target_tokens
            && freed >= target
        {
            break;
        }
        if !is_seeded_full(&history[index]) {
            index += 1;
            continue;
        }
        let before = estimate_message_tokens(&history[index], rc);
        match masked_form(&history[index])? {
            None => {
                history.remove(index);
                freed += before;
                removed += 1;
                modified += 1;
            }
            Some(masked) => {
                let masked = Arc::new(masked);
                freed += before - estimate_message_tokens(&masked, rc);
                history[index] = masked;
                modified += 1;
                index += 1;
            }
        }
    }
    let left = history.iter().filter(|m| is_seeded_full(m)).count() as i64;
    Ok(RemaskResult {
        tokens_freed: freed.max(0),
        messages_removed: removed,
        tagged_left: left,
        messages_modified: modified,
    })
}

/// Whether any message of `history` is a seeded full one: the gate's one
/// look per message, an empty metadata map answering at once.
#[inline]
pub fn has_seeded_full<'a, I>(history: I) -> bool
where
    I: IntoIterator<Item = &'a Arc<Message>>,
{
    history.into_iter().any(|m| is_seeded_full(m))
}
