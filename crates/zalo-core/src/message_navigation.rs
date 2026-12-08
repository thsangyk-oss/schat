//! Exact quoted-message lookup within the currently loaded conversation.
use crate::chat::ChatMessage;
use serde_json::Value;

fn exact_id(value: &Value) -> Option<String> {
    match value {
        Value::String(id) if !id.is_empty() => Some(id.clone()),
        Value::Number(id) if id.is_u64() || id.is_i64() => Some(id.to_string()),
        _ => None,
    }
}

/// Resolve a reference only when exactly one loaded message matches any ID namespace.
/// Text, timestamps, numeric coercion and namespace preference never disambiguate IDs.
pub fn unique_reference_index(messages: &[ChatMessage], reference: &str) -> Option<usize> {
    if !valid_reference(reference) {
        return None;
    }
    let mut matches = messages.iter().enumerate().filter(|(_, message)| {
        message.id == reference
            || message.client_message_id == reference
            || [&message.wire_ref.server_id, &message.wire_ref.client_id]
                .into_iter()
                .flatten()
                .any(|id| exact_id(id).as_deref() == Some(reference))
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

fn valid_reference(reference: &str) -> bool {
    !reference.trim().is_empty() && !reference.bytes().all(|byte| byte == b'0')
}

