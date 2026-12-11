//! Step display-name helpers: checking whether every referenced context and
//! function is present, and turning an unevaluated scalar token into its
//! fallback display text.

use openrunner_expr::{
    ParseError, eq_ignore_case, format_number, is_well_known_function, parse_syntax,
};
use openrunner_protocol::job_message::{Token, TokenValue};

use crate::{Functions, Templates};

/// Extra functions available during step evaluation.
const STEP_FUNCTIONS: [&str; 5] = ["always", "cancelled", "failure", "success", "hashFiles"];

impl Templates<'_> {
    /// Whether every named value and function referenced in `token` (or any
    /// nested token) is present in these contexts or functions.
    ///
    /// # Errors
    ///
    /// A `ParseError` when any expression token is syntactically invalid.
    pub fn has_required_context(&self, token: &Token) -> Result<bool, ParseError> {
        let mut pending = vec![token];
        while let Some(next) = pending.pop() {
            match &next.value {
                TokenValue::Expression(expr) => {
                    if !self.expression_has_context(expr)? {
                        return Ok(false);
                    }
                }
                TokenValue::Sequence(items) => pending.extend(items.iter().rev()),
                TokenValue::Mapping(pairs) => {
                    pending.extend(pairs.iter().rev().flat_map(|(key, value)| [value, key]));
                }
                _ => {}
            }
        }
        Ok(true)
    }

    fn expression_has_context(&self, expression: &str) -> Result<bool, ParseError> {
        let Some(tree) = parse_syntax(expression)? else {
            return Ok(false);
        };
        let has_values = tree
            .named_values()
            .into_iter()
            .all(|name| self.contexts.has_name(name));
        let has_calls = tree
            .functions()
            .into_iter()
            .all(|name| is_well_known_function(name) || self.has_function(name));
        Ok(has_values && has_calls)
    }

    fn has_function(&self, name: &str) -> bool {
        match self.functions {
            Functions::Step => STEP_FUNCTIONS
                .iter()
                .any(|known| eq_ignore_case(known, name)),
            Functions::Job => false,
        }
    }
}

/// The fallback display text of `token` when it cannot be evaluated.
#[must_use]
pub fn scalar_display_string(token: &Token) -> String {
    scalar_display_string_with(token, &simple_format)
}

/// The fallback display text of `token`, formatting `format(...)` calls
/// with `format_fn`.
#[must_use]
pub fn scalar_display_string_with(
    token: &Token,
    format_fn: &dyn Fn(&str, &[&str]) -> Option<String>,
) -> String {
    match &token.value {
        TokenValue::Null | TokenValue::Sequence(_) | TokenValue::Mapping(_) => String::new(),
        TokenValue::Boolean(value) => if *value { "true" } else { "false" }.to_owned(),
        TokenValue::Number(value) => format_number(*value),
        TokenValue::String(text) => trim_display(text),
        TokenValue::Insert => "${{ insert }}".to_owned(),
        TokenValue::Expression(expr) => expression_display(expr, format_fn),
    }
}

/// Leading whitespace and lines after the first line break removed.
#[must_use]
pub fn trim_display(text: &str) -> String {
    let trimmed = text.trim_start_matches([' ', '\t', '\r', '\n']);
    trimmed
        .split(['\r', '\n'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn expression_display(
    expression: &str,
    format_fn: &dyn Fn(&str, &[&str]) -> Option<String>,
) -> String {
    if let Ok(Some(tree)) = parse_syntax(expression)
        && let Some((format, args)) = tree.format_display()
    {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Some(formatted) = format_fn(format, &refs)
            && !formatted.is_empty()
        {
            return trim_display(&formatted);
        }
    }
    trim_display(&format!("${{{{ {expression} }}}}"))
}

fn simple_format(format: &str, args: &[&str]) -> Option<String> {
    let mut out = String::with_capacity(format.len());
    let mut rest = format;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let (piece, advance) = format_piece(tail, args)?;
        out.push_str(piece);
        rest = &tail[advance..];
    }
    out.push_str(rest);
    Some(out)
}

fn format_piece<'a>(tail: &str, args: &'a [&str]) -> Option<(&'a str, usize)> {
    if tail.starts_with("{{") {
        return Some(("{", 2));
    }
    if tail.starts_with("}}") {
        return Some(("}", 2));
    }
    let after_open = tail.strip_prefix('{')?;
    let close = after_open.find('}')?;
    let index_text = &after_open[..close];
    if index_text.is_empty() || !index_text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let index: usize = index_text.parse().ok()?;
    let value = args.get(index)?;
    Some((*value, close + 2))
}

#[cfg(test)]
mod tests {
    use openrunner_protocol::job_message::{ContextData, Token, TokenValue};

    use super::*;
    use crate::Contexts;

    fn expr(text: &str) -> Token {
        Token::new(TokenValue::Expression(text.to_owned()))
    }

    #[test]
    fn required_context_checks_present_contexts_and_functions() {
        let matrix = ContextData::Dictionary(vec![(
            "node".to_owned(),
            Some(ContextData::String("20".to_owned())),
        )]);
        let contexts = Contexts::new([("matrix", Some(&matrix))]);
        let step_templates = Templates::new(&[], &contexts, Functions::Step);
        let job_templates = Templates::new(&[], &contexts, Functions::Job);

        assert_eq!(
            step_templates.has_required_context(&expr("matrix.node")),
            Ok(true)
        );
        assert_eq!(
            step_templates.has_required_context(&expr("github.ref")),
            Ok(false)
        );
        assert_eq!(
            step_templates.has_required_context(&expr("format('{0}', matrix.node) && success()")),
            Ok(true)
        );
        assert_eq!(
            job_templates.has_required_context(&expr("format('{0}', matrix.node) && success()")),
            Ok(false)
        );
        assert_eq!(
            step_templates.has_required_context(&expr("customFunc(matrix.node)")),
            Ok(false)
        );
        assert!(
            step_templates
                .has_required_context(&expr("matrix..node"))
                .is_err()
        );
    }

    #[test]
    fn required_context_checks_nested_sequence_and_mapping_tokens() {
        let matrix = ContextData::Dictionary(vec![]);
        let contexts = Contexts::new([("matrix", Some(&matrix))]);
        let templates = Templates::new(&[], &contexts, Functions::Step);
        let nested = Token::new(TokenValue::Mapping(vec![(
            expr("matrix.a"),
            Token::new(TokenValue::Sequence(vec![expr("vars.b")])),
        )]));
        assert_eq!(templates.has_required_context(&nested), Ok(false));
    }

    #[test]
    fn scalar_display_string_formats_each_token_kind() {
        assert_eq!(
            scalar_display_string(&Token::new(TokenValue::String(
                "  \nhello\nworld".to_owned()
            ))),
            "hello"
        );
        assert_eq!(scalar_display_string(&Token::new(TokenValue::Null)), "");
        assert_eq!(
            scalar_display_string(&Token::new(TokenValue::Boolean(true))),
            "true"
        );
        assert_eq!(
            scalar_display_string(&Token::new(TokenValue::Number(12.5))),
            "12.5"
        );
        assert_eq!(
            scalar_display_string(&Token::new(TokenValue::Insert)),
            "${{ insert }}"
        );
        assert_eq!(
            scalar_display_string(&expr("format('Build {0} ({1})', a || b, c)")),
            "Build ${{ a || b }} (${{ c }})"
        );
        assert_eq!(
            scalar_display_string(&expr("format('{1}', a)")),
            "${{ format('{1}', a) }}"
        );
    }
}
