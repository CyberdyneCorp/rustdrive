//! The answer of `/chat/completions`: the model's words, or why there are none.

use rustdrive_application::ports::{GatewayError, TokenUsage};
use rustdrive_domain::AnswerProblem;
use serde::Deserialize;

use crate::http::bad_answer;

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
}

/// The tokens a request used, in either kind of answer.
#[derive(Deserialize, Default)]
pub(crate) struct Usage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

/// What the gateway counted; zero when it does not say.
pub(crate) fn counted(usage: Option<Usage>) -> TokenUsage {
    let usage = usage.unwrap_or_default();
    TokenUsage {
        input: usage.prompt_tokens,
        output: usage.completion_tokens,
    }
}

/// The model's words in `body`, still unchecked, and what they cost.
pub(crate) fn words(body: &[u8]) -> Result<(String, TokenUsage), GatewayError> {
    let invalid = |usage| bad_answer(AnswerProblem::Invalid, usage);
    let completion: Completion =
        serde_json::from_slice(body).map_err(|_| invalid(TokenUsage::default()))?;
    let usage = counted(completion.usage);
    let choice = completion
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| invalid(usage))?;
    match choice.finish_reason.as_deref() {
        None | Some("stop") => {}
        Some("length") => return Err(bad_answer(AnswerProblem::CutOff, usage)),
        // A tool call, a filter: nobody asked for one.
        Some(_) => return Err(invalid(usage)),
    }
    match choice.message.content {
        Some(words) if !words.trim().is_empty() => Ok((words, usage)),
        _ => Err(bad_answer(AnswerProblem::Empty, usage)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const USAGE: TokenUsage = TokenUsage {
        input: 12,
        output: 3,
    };

    fn completion(content: &serde_json::Value, finish: &serde_json::Value) -> Vec<u8> {
        json!({
            "id": "x",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                "finish_reason": finish}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15},
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn words_come_with_their_cost() {
        let body = completion(&json!("hello"), &json!("stop"));
        assert_eq!(words(&body), Ok(("hello".to_owned(), USAGE)));
        let body = br#"{"choices":[{"message":{"content":"a"}}]}"#;
        assert_eq!(words(body), Ok(("a".to_owned(), TokenUsage::default())));
    }

    #[test]
    fn unusable_answers_still_count_their_tokens() {
        let cases = [
            (json!(""), json!("stop"), AnswerProblem::Empty),
            (json!(" \n"), json!("stop"), AnswerProblem::Empty),
            (json!(null), json!("stop"), AnswerProblem::Empty),
            (
                json!("{\"summary\":"),
                json!("length"),
                AnswerProblem::CutOff,
            ),
            (json!(""), json!("length"), AnswerProblem::CutOff),
            (json!(null), json!("tool_calls"), AnswerProblem::Invalid),
        ];
        for (content, finish, problem) in cases {
            let answer = words(&completion(&content, &finish));
            assert_eq!(
                answer,
                Err(bad_answer(problem, USAGE)),
                "{content} {finish}"
            );
        }
    }

    #[test]
    fn another_structure_is_invalid() {
        let invalid = Err(bad_answer(AnswerProblem::Invalid, TokenUsage::default()));
        for body in [&b""[..], b"<html>", b"{}", b"[]", br#"{"choices":[]}"#] {
            assert_eq!(words(body), invalid);
        }
    }
}
