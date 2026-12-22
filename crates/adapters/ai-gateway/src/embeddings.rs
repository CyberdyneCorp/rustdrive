//! `/embeddings`: one vector per text.

use rustdrive_application::ports::{EmbedBatch, Embeddings, GatewayError, TokenUsage};
use rustdrive_domain::AnswerProblem;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat::{Usage, counted};
use crate::http::bad_answer;

#[derive(Deserialize)]
struct Answer {
    data: Vec<Item>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Item {
    index: usize,
    embedding: Vec<f32>,
}

pub(crate) fn request(model: &str, batch: &EmbedBatch) -> Value {
    json!({"model": model, "input": batch.texts(), "encoding_format": "float"})
}

/// The `expected` vectors in `body`, in the order of their texts.
pub(crate) fn vectors(
    body: &[u8],
    expected: usize,
) -> Result<(Embeddings, TokenUsage), GatewayError> {
    let invalid = |usage| bad_answer(AnswerProblem::Invalid, usage);
    let answer: Answer =
        serde_json::from_slice(body).map_err(|_| invalid(TokenUsage::default()))?;
    let usage = counted(answer.usage);
    let vectors = in_order(answer.data, expected).ok_or_else(|| invalid(usage))?;
    Ok((Embeddings(vectors), usage))
}

/// The vectors by index: each index of `0..expected` once, all of one length, all finite.
fn in_order(mut items: Vec<Item>, expected: usize) -> Option<Vec<Vec<f32>>> {
    items.sort_by_key(|item| item.index);
    let indexes = items.iter().map(|item| item.index);
    if !indexes.eq(0..expected) {
        return None;
    }
    let length = items.first()?.embedding.len();
    let sound = |item: &Item| {
        item.embedding.len() == length && item.embedding.iter().all(|number| number.is_finite())
    };
    let all = length > 0 && items.iter().all(sound);
    all.then(|| items.into_iter().map(|item| item.embedding).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(data: &str) -> Option<Vec<Vec<f32>>> {
        let body = format!(r#"{{"data":{data},"usage":{{"prompt_tokens":4}}}}"#);
        match vectors(body.as_bytes(), 2) {
            Ok((Embeddings(vectors), usage)) => {
                assert_eq!((usage.input, usage.output), (4, 0));
                Some(vectors)
            }
            Err(GatewayError::BadAnswer { problem, .. }) => {
                assert_eq!(problem, AnswerProblem::Invalid);
                None
            }
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn vectors_follow_their_index() {
        let data = r#"[{"index":1,"embedding":[3,4]},{"index":0,"embedding":[1,2.5]}]"#;
        assert_eq!(read(data), Some(vec![vec![1.0, 2.5], vec![3.0, 4.0]]));
    }

    #[test]
    fn incomplete_or_odd_batches_are_refused() {
        for data in [
            "[]",
            r#"[{"index":0,"embedding":[1]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":0,"embedding":[2]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":2,"embedding":[2]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":1,"embedding":[2]},{"index":2,"embedding":[3]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":1,"embedding":[2,3]}]"#,
            r#"[{"index":0,"embedding":[]},{"index":1,"embedding":[]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":1,"embedding":[1e200]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":1,"embedding":"AACAPw=="}]"#,
        ] {
            assert_eq!(read(data), None, "{data}");
        }
    }
}
