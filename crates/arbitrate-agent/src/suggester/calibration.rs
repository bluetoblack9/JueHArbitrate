use arbitrate_core::{
    i18n::{Arg, format_message},
    types::Message,
};

use super::matching::{normalized_match, truncate};

const CALIBRATION: &str = "[calibration] Prior turn predicted the user would say: %q. They actually said: %q. Update your model of the user's intent for this turn.";
const ACTUAL_PREFIX_CHARS: usize = 60;

/// Inserts a temporary system note before a user message that diverged from the prior prediction.
pub fn inject_calibration(messages: &[Message]) -> Vec<Message> {
    let Some((actual, history)) = messages.split_last() else {
        return Vec::new();
    };
    let previous = history.iter().rev().find(|message| message.role != "tool");
    if let Some(previous) = previous
        && actual.role == "user"
        && previous.role == "assistant"
        && !previous.predicted_next.is_empty()
        && !normalized_match(&actual.content, &previous.predicted_next)
    {
        let content = format_message(
            CALIBRATION,
            &[
                Arg::from(previous.predicted_next.as_str()),
                Arg::from(truncate(&actual.content, ACTUAL_PREFIX_CHARS).into_owned()),
            ],
        );
        let mut output = Vec::with_capacity(messages.len() + 1);
        output.extend_from_slice(history);
        output.push(Message {
            role: "system".into(),
            content,
            ..Message::default()
        });
        output.push(actual.clone());
        return output;
    }
    messages.to_vec()
}
