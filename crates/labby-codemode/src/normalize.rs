//! User-code normalization for the Code Mode sandbox.

mod script;

use script::{Script, Statement, skip_blank};

/// Normalize user-submitted code before sandbox execution.
///
/// The execute wrapper evaluates `code` as a FUNCTION EXPRESSION
/// (`const __codeModeMain = ({code}); ... return await __codeModeMain();`), so
/// every tolerated input shape must reduce to a *bare parenthesized function
/// expression with no trailing invocation*. A self-invoking IIFE or a trailing
/// `main();` call would break the wrapper (the grouping would contain a Promise
/// or two statements). Transforms:
/// 1. Strip markdown fences (```javascript/typescript/``` wrappers), and the
///    comments before and after the script.
/// 2. Bare `function main` / `async function main` declarations are wrapped and
///    called from an async arrow.
/// 3. `export default [async] function` → strip `export default ` and
///    parenthesize the function expression — NO trailing IIFE `()`.
/// 4. A bare arrow `async () => {...}` passes through unchanged (it is already a
///    function expression).
/// 5. Loose statements / trailing expressions are wrapped in `async () => { ... }`;
///    if the last statement is an expression, it is returned. Statements end
///    where JavaScript ends them, with or without a `;`.
/// 6. `export default <X>` preceded by prologue statements keeps the prologue
///    and invokes the default-export entry so it closes over those bindings.
/// 7. Loose statements that define an entry function and never call it would
///    run nothing and report success, so that function is called.
///
/// Only `execute` normalizes the caller's code through this before handing it to
/// the runner. `search` passes its code to the runner *raw* (no
/// normalization) so that a non-function search input still surfaces as a
/// contract error instead of being silently wrapped into a valid async arrow.
///
/// Exposed (`pub`) so integration tests can normalize a body form and pipe the
/// exact post-normalize string through the runner end to end.
pub fn normalize_user_code(code: &str) -> String {
    normalize(strip_code_fences(code.trim()), true)
}

/// `may_export` is false for the value of an `export default`, which cannot hold
/// another one. Without it, a caller could make this recurse without end.
fn normalize(code: &str, may_export: bool) -> String {
    let code = &code[skip_blank(code, 0).0..];
    if let Some(inner) = code
        .strip_prefix("export default")
        .filter(|inner| may_export && inner.starts_with(char::is_whitespace))
    {
        let inner = inner.trim_start();
        if inner.starts_with("async function") || inner.starts_with("function") {
            return call_default_function(inner);
        }
        if inner.starts_with("class") {
            let inner = strip_tail(inner, &Script::read(inner));
            return format!("async () => {{\nreturn ({inner});\n}}");
        }
        return normalize(inner, false);
    }
    let script = Script::read(code);
    let code = strip_tail(code, &script);
    if code.is_empty() {
        return "async () => {}".to_string();
    }
    if let [only] = script.statements.as_slice() {
        if let Some(name) = function_name(&script, only) {
            return format!("async () => {{\n{code}\nreturn {name}();\n}}");
        }
        if is_nameless_function(&script) || is_arrow(&script) {
            return code.to_string();
        }
    }
    if may_export && let Some((prologue, value)) = split_prologue_export_default(code, &script) {
        let value = strip_trailing_named_exports(value)
            .trim()
            .trim_end_matches(';')
            .trim();
        if !value.is_empty() {
            let prologue = strip_prologue_exports(prologue);
            let entry = normalize(&format!("export default {value}"), true);
            return format!("async () => {{\n{prologue}\nreturn await ({entry})();\n}}");
        }
    }
    wrap_loose_code_as_async_arrow(code, &script)
}

/// The body that calls the function which `code`, the text after an `export
/// default`, starts with. What follows it, such as helpers, runs first, as in a
/// module.
fn call_default_function(code: &str) -> String {
    let script = Script::read(code);
    let code = strip_tail(code, &script);
    let [function, rest @ ..] = script.statements.as_slice() else {
        return "async () => {}".to_string();
    };
    if rest.is_empty() {
        return format!("async () => {{\nreturn ({code})();\n}}");
    }
    let (function_code, rest_code) = code.split_at(script.end_of(function));
    let rest_code = strip_prologue_exports(rest_code.trim_start_matches(';'));
    let Some(name) = function_name(&script, function) else {
        return format!("async () => {{\n{rest_code}\nreturn ({function_code})();\n}}");
    };
    if rest
        .iter()
        .any(|statement| script.mentions(name, statement.tokens.clone()))
    {
        let code = format!("{function_code}\n{rest_code}");
        return wrap_loose_code_as_async_arrow(&code, &Script::read(&code));
    }
    format!("async () => {{\n{function_code}\n{rest_code}\nreturn {name}();\n}}")
}

/// `code` without the comments and `;`s after its last statement.
fn strip_tail<'a>(code: &'a str, script: &Script<'_>) -> &'a str {
    let end = script
        .statements
        .last()
        .map_or(0, |last| script.end_of(last));
    &code[..end]
}

const MAX_PROLOGUE_EXPORT_CANDIDATES: usize = 8;

/// Split `{prologue} export default {value}` into the prologue and the
/// default-export value. The `export` has to start a statement of its own.
///
/// Valid source has at most one default export, so only the first
/// [`MAX_PROLOGUE_EXPORT_CANDIDATES`] occurrences are tried.
fn split_prologue_export_default<'a>(
    code: &'a str,
    script: &Script<'_>,
) -> Option<(&'a str, &'a str)> {
    script
        .tokens
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0].text == "export" && pair[1].text == "default")
        .take(MAX_PROLOGUE_EXPORT_CANDIDATES)
        .find(|(index, _)| {
            script
                .statements
                .binary_search_by_key(index, |statement| statement.tokens.start)
                .is_ok()
        })
        .map(|(_, pair)| (code[..pair[0].start].trim_end(), &code[pair[1].end..]))
}

fn wrap_loose_code_as_async_arrow(code: &str, script: &Script<'_>) -> String {
    if !ends_with_answer(code, script)
        && let Some(call) = call_to_uncalled_entry(script)
    {
        return format!("async () => {{\n{code}\n{call}\n}}");
    }
    // Declarations are hoisted, so they may as well follow the answer.
    let last = script
        .statements
        .iter()
        .rfind(|statement| !is_function_declaration(script, statement))
        .filter(|statement| is_returnable_expression(script, statement));
    let Some(last) = last else {
        return format!("async () => {{\n{code}\n}}");
    };
    let (start, end) = (script.start_of(last), script.end_of(last));
    // A function is no answer: it was meant to run.
    let answer = Script::read(&code[start..end]);
    let call = if is_nameless_function(&answer) || is_arrow(&answer) {
        "()"
    } else {
        ""
    };
    let mut body = String::new();
    for part in [
        code[..start].trim_end(),
        &format!("return ({}){call}", &code[start..end]),
        code[end..].trim_start_matches(';').trim(),
    ] {
        if !part.is_empty() {
            body.push_str(part);
            body.push('\n');
        }
    }
    format!("async () => {{\n{body}}}")
}

/// Whether the script ends with an expression of its own to return. A function
/// it also holds was then not forgotten, and running it could change things.
fn ends_with_answer(code: &str, script: &Script<'_>) -> bool {
    script.statements.last().is_some_and(|last| {
        if is_function_declaration(script, last) || !is_returnable_expression(script, last) {
            return false;
        }
        let answer = Script::read(&code[script.start_of(last)..script.end_of(last)]);
        !is_nameless_function(&answer) && !is_arrow(&answer)
    })
}

/// The call that a script forgot: it defines a function to run, mentions it
/// nowhere else, and so would do nothing. That function is `main`, or the last
/// one when the script holds nothing but functions.
fn call_to_uncalled_entry(script: &Script<'_>) -> Option<String> {
    let only_functions = script
        .statements
        .iter()
        .all(|statement| is_function_declaration(script, statement));
    let mut entries = std::collections::HashMap::new();
    for (index, statement) in script.statements.iter().enumerate() {
        let tokens = script.tokens_of(statement);
        if let Some(name) = function_name(script, statement) {
            if name == "main" || only_functions {
                entries.insert(name, (index, format!("return {name}();")));
            }
        } else if let [keyword, name, equals, ..] = tokens
            && matches!(keyword.text, "const" | "let" | "var")
            && name.text == "main"
            && equals.text == "="
        {
            // Only running the script shows whether it is a function.
            let call = "return typeof main === \"function\" ? main() : undefined;".to_string();
            entries.insert(name.text, (index, call));
        }
    }
    for (index, statement) in script.statements.iter().enumerate() {
        let comma = script.first_comma(statement);
        for (at, token) in statement
            .tokens
            .clone()
            .zip(script.tokens_of(statement))
            .filter(|(_, token)| token.is_word())
        {
            if entries.get(token.text).is_some_and(|(own, _)| {
                (*own != index || comma.is_some_and(|comma| comma < at)) && !script.is_property(at)
            }) {
                entries.remove(token.text);
            }
        }
    }
    entries
        .into_iter()
        .max_by_key(|(name, (index, _))| (*name == "main", *index))
        .map(|(_, (_, call))| call)
}

fn strip_code_fences(code: &str) -> &str {
    let trimmed = code.trim();
    for lang in ["javascript", "typescript", "tsx", "jsx", "js", "ts", ""] {
        let prefix = if lang.is_empty() {
            "```\n".to_string()
        } else {
            format!("```{lang}\n")
        };
        if let Some(stripped) = trimmed.strip_prefix(&prefix)
            && let Some(inner) = stripped.strip_suffix("```")
        {
            return inner.trim();
        }
    }
    trimmed
}

fn strip_prologue_exports(prologue: &str) -> String {
    let mut out = Vec::new();
    for line in prologue.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") || trimmed.starts_with("export {") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("export ") {
            let indent_len = line.len() - trimmed.len();
            out.push(format!("{}{}", &line[..indent_len], rest));
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

fn strip_trailing_named_exports(value: &str) -> &str {
    for marker in ["\nexport ", "\r\nexport "] {
        if let Some((before, _)) = value.split_once(marker) {
            return before;
        }
    }
    value
}

/// The token texts of `statement` after a leading `async`.
fn after_async<'a>(script: &'a Script<'a>, statement: &Statement) -> &'a [script::Token<'a>] {
    let tokens = script.tokens_of(statement);
    match tokens {
        [first, rest @ ..] if first.text == "async" => rest,
        _ => tokens,
    }
}

/// The name of the function that `statement` declares. A generator does no work
/// when it is called, so it has none here.
fn function_name<'a>(script: &'a Script<'a>, statement: &Statement) -> Option<&'a str> {
    match after_async(script, statement) {
        [function, name, ..] if function.text == "function" && name.is_word() => Some(name.text),
        _ => None,
    }
}

fn is_function_declaration(script: &Script<'_>, statement: &Statement) -> bool {
    matches!(after_async(script, statement),
        [function, name, ..] if function.text == "function" && name.text != "(")
}

/// Whether the script in its entirety is `[async] function (..) {..}`.
fn is_nameless_function(script: &Script<'_>) -> bool {
    let start = usize::from(script.tokens[0].text == "async");
    script
        .tokens
        .get(start)
        .is_some_and(|token| token.text == "function")
        && script
            .closing_of(start + 1, "(")
            .and_then(|end| script.closing_of(end + 1, "{"))
            .is_some_and(|end| script.end_of_tokens(end))
}

/// Whether the script, which is one statement, is an arrow function.
fn is_arrow(script: &Script<'_>) -> bool {
    let is = |index: usize, text: &str| {
        script
            .tokens
            .get(index)
            .is_some_and(|token| token.text == text)
    };
    // A single enclosing pair may group the entire arrow expression.
    let grouped = script
        .closing_of(0, "(")
        .is_some_and(|end| script.end_of_tokens(end));
    let mut at = usize::from(grouped);
    if is(at, "async") && !is(at + 1, "=>") {
        at += 1;
    }
    match script.closing_of(at, "(") {
        Some(end) => is(end + 1, "=>"),
        None => script.tokens.get(at).is_some_and(script::Token::is_word) && is(at + 1, "=>"),
    }
}

fn is_returnable_expression(script: &Script<'_>, statement: &Statement) -> bool {
    let texts: Vec<&str> = script
        .tokens_of(statement)
        .iter()
        .take(3)
        .map(|token| token.text)
        .collect();
    match texts.as_slice() {
        [
            "const" | "let" | "var" | "return" | "if" | "for" | "while" | "do" | "switch" | "try"
            | "function" | "class" | "throw" | "export" | "import",
            ..,
        ] => false,
        // An object, unless it can only be a block.
        ["{", "}" | "[" | ".", ..] | ["{", _, "," | ":" | "}"] => true,
        ["{", ..] => false,
        // `label: for (..) ..`
        [_, ":", ..] => false,
        _ => true,
    }
}

#[cfg(test)]
mod run_tests;
