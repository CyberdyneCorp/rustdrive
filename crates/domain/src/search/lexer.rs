//! Tokens of the filter language (design D-3.3).
//!
//! ```text
//! token   = "(" | ")" | "[" | "]" | "," | op | string | number | label | word
//! op      = "=" | "!=" | "<" | "<=" | ">" | ">=" | "~"
//! string  = '"' { any character but '"' and '\' | '\"' | '\\' } '"'
//! number  = [ "-" ] digit { digit } [ "." digit { digit } ] [ ( "e" | "E" ) [ "+" | "-" ] digit { digit } ]
//! label   = "label:" { letter | digit | "-" | "_" | "." }   (the parser checks the name)
//! word    = ( letter | "_" ) { letter | digit | "_" | "." }
//! ```
//!
//! Words are field names (`name`, `metadata.legal.contract.status`), the keywords `AND`, `OR`,
//! `NOT`, the operators `in` and `exists`, and `true`/`false`; the parser tells them apart.
//! Offsets are character (Unicode scalar) offsets, like [`Span`].

use super::QueryError;
use super::ast::Span;
use super::fields::Operator;

/// What a token is.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    /// `=`, `!=`, `<`, `<=`, `>`, `>=` or `~`.
    Op(Operator),
    /// A string literal, unescaped.
    String(String),
    /// A finite number.
    Number(f64),
    /// `label:<name>`: the name as written, checked by the parser.
    Label(String),
    /// A field name, keyword, `in`, `exists`, `true` or `false`.
    Word(String),
}

/// A token and where it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// The tokens of `query`, left to right.
pub fn tokenize(query: &str) -> Result<Vec<Token>, QueryError> {
    let mut lexer = Lexer {
        chars: query.chars().collect(),
        pos: 0,
    };
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next_token()? {
        tokens.push(token);
    }
    Ok(tokens)
}

struct Lexer {
    chars: Vec<char>,
    pos: usize,
}

impl Lexer {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.pos + ahead).copied()
    }

    fn next_token(&mut self) -> Result<Option<Token>, QueryError> {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        let start = self.pos;
        let kind = match c {
            '"' => self.string()?,
            '-' | '0'..='9' => self.number()?,
            c if c.is_ascii_alphabetic() || c == '_' => self.word(),
            _ => self.punct(c)?,
        };
        Ok(Some(Token {
            kind,
            span: Span::new(start, self.pos),
        }))
    }

    fn punct(&mut self, c: char) -> Result<TokenKind, QueryError> {
        let single = match c {
            '(' => Some(TokenKind::LParen),
            ')' => Some(TokenKind::RParen),
            '[' => Some(TokenKind::LBracket),
            ']' => Some(TokenKind::RBracket),
            ',' => Some(TokenKind::Comma),
            _ => None,
        };
        if let Some(kind) = single {
            self.pos += 1;
            return Ok(kind);
        }
        self.operator(c)
    }

    fn operator(&mut self, c: char) -> Result<TokenKind, QueryError> {
        let two: String = [c, self.peek_at(1).unwrap_or(' ')].iter().collect();
        if let Some(op) = Operator::from_token(&two) {
            self.pos += 2;
            return Ok(TokenKind::Op(op));
        }
        match Operator::from_token(&c.to_string()) {
            Some(op @ (Operator::Eq | Operator::Lt | Operator::Gt | Operator::Contains)) => {
                self.pos += 1;
                Ok(TokenKind::Op(op))
            }
            _ => Err(QueryError::new(
                self.pos,
                format!("unexpected character `{c}`"),
            )),
        }
    }

    fn string(&mut self) -> Result<TokenKind, QueryError> {
        let start = self.pos;
        self.pos += 1;
        let mut value = String::new();
        loop {
            match self.peek() {
                None => return Err(QueryError::new(start, "unterminated string")),
                Some('"') => break,
                Some('\\') => value.push(self.escape()?),
                Some(c) => value.push(c),
            }
            self.pos += 1;
        }
        self.pos += 1;
        Ok(TokenKind::String(value))
    }

    /// At a `\`: steps onto the escaped character and returns it.
    fn escape(&mut self) -> Result<char, QueryError> {
        let at = self.pos;
        self.pos += 1;
        match self.peek() {
            Some(c @ ('"' | '\\')) => Ok(c),
            _ => Err(QueryError::new(
                at,
                r#"only `\"` and `\\` are escapes in a string"#,
            )),
        }
    }

    fn number(&mut self) -> Result<TokenKind, QueryError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        let invalid = || QueryError::new(start, "invalid number");
        if !self.digits() {
            return Err(invalid());
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            if !self.digits() {
                return Err(invalid());
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            if !self.digits() {
                return Err(invalid());
            }
        }
        if self.peek().is_some_and(is_word_char) {
            return Err(invalid());
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        match text.parse::<f64>() {
            Ok(n) if n.is_finite() => Ok(TokenKind::Number(n)),
            _ => Err(QueryError::new(start, "a number must be finite")),
        }
    }

    /// Consumes ASCII digits; whether there was at least one.
    fn digits(&mut self) -> bool {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn word(&mut self) -> TokenKind {
        let start = self.pos;
        while self.peek().is_some_and(is_word_char) {
            self.pos += 1;
        }
        let word: String = self.chars[start..self.pos].iter().collect();
        if word == "label" && self.peek() == Some(':') {
            self.pos += 1;
            let name_start = self.pos;
            while self.peek().is_some_and(|c| is_word_char(c) || c == '-') {
                self.pos += 1;
            }
            let name: String = self.chars[name_start..self.pos].iter().collect();
            return TokenKind::Label(name);
        }
        TokenKind::Word(word)
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(query: &str) -> Vec<TokenKind> {
        tokenize(query)
            .unwrap()
            .into_iter()
            .map(|t| t.kind)
            .collect()
    }

    fn word(w: &str) -> TokenKind {
        TokenKind::Word(w.into())
    }

    #[test]
    fn every_token_kind_is_recognized() {
        assert_eq!(
            kinds(r#"( ) [ ] , = != < <= > >= ~ "s" -1.5e3 label:Q4-x metadata.a.b.c_1 in"#),
            [
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::LBracket,
                TokenKind::RBracket,
                TokenKind::Comma,
                TokenKind::Op(Operator::Eq),
                TokenKind::Op(Operator::Ne),
                TokenKind::Op(Operator::Lt),
                TokenKind::Op(Operator::Le),
                TokenKind::Op(Operator::Gt),
                TokenKind::Op(Operator::Ge),
                TokenKind::Op(Operator::Contains),
                TokenKind::String("s".into()),
                TokenKind::Number(-1500.0),
                TokenKind::Label("Q4-x".into()),
                word("metadata.a.b.c_1"),
                word("in"),
            ]
        );
    }

    #[test]
    fn operators_need_no_spaces() {
        assert_eq!(
            kinds("size<=10"),
            [
                word("size"),
                TokenKind::Op(Operator::Le),
                TokenKind::Number(10.0)
            ]
        );
        assert_eq!(
            kinds(r#"name~"x""#),
            [
                word("name"),
                TokenKind::Op(Operator::Contains),
                TokenKind::String("x".into())
            ]
        );
    }

    #[test]
    fn spans_count_characters_not_bytes() {
        let tokens = tokenize("\"été\"  AND").unwrap();
        assert_eq!(tokens[0].span, Span::new(0, 5));
        assert_eq!(tokens[1].span, Span::new(7, 10));
    }

    #[test]
    fn strings_unescape_quotes_and_backslashes_only() {
        assert_eq!(
            kinds(r#""x' OR 1=1 -- \"q\" \\ é""#),
            [TokenKind::String(r#"x' OR 1=1 -- "q" \ é"#.into())]
        );
        assert_eq!(
            kinds("\"line\nbreak\""),
            [TokenKind::String("line\nbreak".into())]
        );
        let err = tokenize(r#"name = "a\nb""#).unwrap_err();
        assert_eq!(err.offset, 9);
        let err = tokenize(r#"name = "open"#).unwrap_err();
        assert_eq!(
            (err.offset, err.message.as_str()),
            (7, "unterminated string")
        );
    }

    #[test]
    fn numbers_are_finite_and_well_formed() {
        assert_eq!(
            kinds("0 1e-7 2E+3"),
            [
                TokenKind::Number(0.0),
                TokenKind::Number(1e-7),
                TokenKind::Number(2000.0)
            ]
        );
        for (bad, offset) in [
            ("size < 1e999", 7),
            ("size < -", 7),
            ("1.", 0),
            ("1e", 0),
            ("12ab", 0),
        ] {
            assert_eq!(tokenize(bad).unwrap_err().offset, offset, "{bad}");
        }
    }

    #[test]
    fn unknown_characters_are_pointed_at() {
        for (bad, offset) in [("name ! x", 5), ("a & b", 2), ("é", 0)] {
            let err = tokenize(bad).unwrap_err();
            assert_eq!(err.offset, offset, "{bad}: {err}");
        }
    }

    #[test]
    fn label_names_may_be_empty_for_the_parser_to_reject() {
        assert_eq!(kinds("label:"), [TokenKind::Label(String::new())]);
        assert_eq!(kinds("label:a.b"), [TokenKind::Label("a.b".into())]);
        assert_eq!(
            tokenize("label :x").unwrap_err().offset,
            6,
            "`label` alone is a word"
        );
    }
}
