//! A JSON document laid out like `serde_json`'s pretty printer (two-space indent), with keys,
//! strings and numbers in color: `meta get` and friends.

use serde_json::Value;

use super::render::lines;
use super::text::{Line, Span, Tone};

const INDENT: &str = "  ";

/// `value` pretty-printed in color.
pub fn json(value: &Value) -> Option<String> {
    let mut printer = Printer::default();
    printer.value(value, 0);
    printer.lines.push(printer.current);
    lines(&printer.lines)
}

#[derive(Default)]
struct Printer {
    lines: Vec<Line>,
    current: Line,
}

impl Printer {
    fn push(&mut self, text: impl Into<String>, tone: Tone) {
        self.current.push(Span::new(text, tone));
    }

    /// Ends the line and starts the next at `depth`.
    fn break_line(&mut self, depth: usize) {
        let line = std::mem::take(&mut self.current);
        self.lines.push(line);
        self.push(INDENT.repeat(depth), Tone::Plain);
    }

    fn value(&mut self, value: &Value, depth: usize) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                self.push("{", Tone::Plain);
                for (index, (key, item)) in map.iter().enumerate() {
                    self.separate(index, depth + 1);
                    self.push(quoted(key), Tone::Key);
                    self.push(": ", Tone::Plain);
                    self.value(item, depth + 1);
                }
                self.break_line(depth);
                self.push("}", Tone::Plain);
            }
            Value::Array(items) if !items.is_empty() => {
                self.push("[", Tone::Plain);
                for (index, item) in items.iter().enumerate() {
                    self.separate(index, depth + 1);
                    self.value(item, depth + 1);
                }
                self.break_line(depth);
                self.push("]", Tone::Plain);
            }
            scalar => self.push(scalar.to_string(), scalar_tone(scalar)),
        }
    }

    /// A comma after the previous member, then a new line.
    fn separate(&mut self, index: usize, depth: usize) {
        if index > 0 {
            self.push(",", Tone::Plain);
        }
        self.break_line(depth);
    }
}

fn quoted(key: &str) -> String {
    Value::String(key.to_owned()).to_string()
}

fn scalar_tone(value: &Value) -> Tone {
    match value {
        Value::String(_) => Tone::Literal,
        Value::Number(_) | Value::Bool(_) => Tone::Number,
        _ => Tone::Muted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::{strip, visible};
    use serde_json::json as doc;

    #[test]
    fn the_layout_is_serde_jsons_pretty_layout() {
        let value = doc!({"status": "draft", "parties": ["ACME", 2, null], "empty": {}, "n": []});
        let styled = json(&value).unwrap();
        assert_eq!(
            strip(&styled),
            serde_json::to_string_pretty(&value).unwrap()
        );
    }

    #[test]
    fn keys_strings_numbers_and_null_have_their_colors() {
        let styled = json(&doc!({"a": "x", "b": 1, "c": null})).unwrap();
        assert_eq!(
            visible(&styled),
            "{\n  [36]\"a\"[/]: [32]\"x\"[/],\n  [36]\"b\"[/]: [33]1[/],\n  [36]\"c\"[/]: [2]null[/]\n}"
        );
    }
}
