//! Reads a script far enough to tell its top-level statements apart.
//!
//! Not a parser: QuickJS reports syntax errors. It only has to agree with
//! JavaScript on where strings, templates, regular expressions and comments
//! end, and on where one statement stops and the next one starts.

mod lex;

pub(super) use lex::skip_blank;
use lex::{LINE_ENDS, is_word, regex_len, string_len};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// An identifier, a keyword or a number.
    Word,
    /// A string, a regular expression, or a template's text up to a `${`.
    Text,
    Punct,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token<'a> {
    pub(super) text: &'a str,
    pub(super) start: usize,
    pub(super) end: usize,
    /// How many brackets are open around it. A bracket counts as outside itself.
    pub(super) depth: usize,
    kind: Kind,
}

/// A top-level statement: the range of its tokens, without a closing `;`.
#[derive(Clone, Debug)]
pub(super) struct Statement {
    pub(super) tokens: std::ops::Range<usize>,
}

pub(super) struct Script<'a> {
    pub(super) tokens: Vec<Token<'a>>,
    pub(super) statements: Vec<Statement>,
}

/// What the token just read leaves the reader waiting for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    /// A complete statement: whatever follows is a new one.
    Statement,
    /// `if (..)`, `else`, `label:`: a statement that belongs to this one.
    Head,
    /// A value, which an operator, a call or an index can continue.
    Value,
    /// `a++`, which can go on with an operator but not with a call or an index.
    Postfix,
    /// The `}` of an arrow function, which nothing can continue.
    ArrowBody,
    /// `=>`, where a `{` opens a body and not an object.
    Arrow,
    /// An operator, an opening bracket: a value has to follow.
    Operator,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    /// Statements: the script itself, a block or a function body.
    Statements,
    /// An object, a class body, a list or arguments.
    Values,
    /// `${` in a template.
    Template,
}

/// A keyword whose brackets are still to come.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    /// `if`, `for`, `while`, `with`, `switch`, `catch`.
    Control,
    /// The `while` that ends a `do`.
    DoWhile,
    /// `function`, and whether it is a declaration.
    Function(bool),
    /// `class`, and whether it is a declaration.
    Class(bool),
}

struct Level {
    open: Open,
    /// What the closing bracket leaves behind.
    then: After,
    pending: Option<Pending>,
    /// `?`s whose `:` is still to come.
    ternaries: usize,
    /// A `do` whose `while` is still to come.
    in_do: bool,
}

impl Level {
    fn new(open: Open, then: After) -> Self {
        Self {
            open,
            then,
            pending: None,
            ternaries: 0,
            in_do: false,
        }
    }
}

struct Reader<'a> {
    code: &'a str,
    at: usize,
    script: Script<'a>,
    /// Never empty: the first level is the script itself.
    levels: Vec<Level>,
    after: After,
    /// Only `export`, `default` and `async` stand between here and the start of
    /// the statement, so a `function` or `class` is a declaration.
    declares: bool,
    no_regex_before: usize,
}

impl<'a> Script<'a> {
    pub(super) fn read(code: &'a str) -> Self {
        let mut reader = Reader {
            code,
            at: 0,
            script: Script {
                tokens: Vec::new(),
                statements: Vec::new(),
            },
            levels: vec![Level::new(Open::Statements, After::Statement)],
            after: After::Statement,
            declares: false,
            no_regex_before: 0,
        };
        while reader.token() {}
        reader.script
    }

    pub(super) fn tokens_of(&self, statement: &Statement) -> &[Token<'a>] {
        &self.tokens[statement.tokens.clone()]
    }

    pub(super) fn start_of(&self, statement: &Statement) -> usize {
        self.tokens[statement.tokens.start].start
    }

    pub(super) fn end_of(&self, statement: &Statement) -> usize {
        self.tokens[statement.tokens.end - 1].end
    }

    /// Whether only `;`s follow the token at `index`.
    pub(super) fn end_of_tokens(&self, index: usize) -> bool {
        self.tokens[index + 1..]
            .iter()
            .all(|token| token.text == ";")
    }

    /// Where the `bracket` that is the token at `open` closes, as a token index.
    pub(super) fn closing_of(&self, open: usize, bracket: &str) -> Option<usize> {
        let opening = self
            .tokens
            .get(open)
            .filter(|token| token.text == bracket)?;
        (open + 1..self.tokens.len()).find(|&index| self.tokens[index].depth == opening.depth)
    }

    /// Whether one of `tokens` is the variable `name`.
    pub(super) fn mentions(&self, name: &str, tokens: std::ops::Range<usize>) -> bool {
        tokens.into_iter().any(|at| {
            self.tokens[at].is_word() && self.tokens[at].text == name && !self.is_property(at)
        })
    }

    /// Where the later parts of `statement` start, as `b` does in
    /// `const a = 1, b = 2`: the first comma outside brackets, as a token index.
    pub(super) fn first_comma(&self, statement: &Statement) -> Option<usize> {
        statement.tokens.clone().find(|&index| {
            let token = &self.tokens[index];
            token.text == "," && token.depth == 0
        })
    }

    /// Whether the word at `index` names a property, as in `a.main`.
    pub(super) fn is_property(&self, index: usize) -> bool {
        index > 0 && matches!(self.tokens[index - 1].text, "." | "?.")
    }
}

impl Reader<'_> {
    fn level(&mut self) -> &mut Level {
        self.levels.last_mut().expect("the script's own level")
    }

    fn token(&mut self) -> bool {
        let (start, newline) = skip_blank(self.code, self.at);
        let Some(first) = self.code[start..].chars().next() else {
            return false;
        };
        let (kind, end) = self.lex(start, first, newline);
        let text = &self.code[start..end];
        self.at = end;
        if text == "}" && self.level().open == Open::Template {
            self.levels.pop();
            self.template(start, end);
            return true;
        }
        if matches!(text, ")" | "]" | "}") && self.levels.len() > 1 {
            self.after = self.level().then;
            self.levels.pop();
            self.push(kind, start, end);
            return true;
        }
        self.end_statement(kind, text, newline);
        if first == '`' {
            self.template(start, end);
            return true;
        }
        self.push(kind, start, end);
        match kind {
            Kind::Word => self.word(text),
            Kind::Text => self.follow(After::Value),
            Kind::Punct => self.punct(text, newline),
        }
        true
    }

    /// The kind and the end of the token at `start`. A `` ` `` and the `}` of a
    /// `${..}` are read on by [`Self::template`].
    fn lex(&mut self, start: usize, first: char, newline: bool) -> (Kind, usize) {
        let rest = &self.code[start..];
        let punct = |len: usize| (Kind::Punct, start + len);
        match first {
            '\'' | '"' => (Kind::Text, start + string_len(rest, first)),
            '/' => {
                let divides = match self.after {
                    After::Value | After::Postfix => true,
                    After::ArrowBody => !newline,
                    _ => start < self.no_regex_before,
                };
                if divides {
                    return punct(1);
                }
                match regex_len(rest) {
                    Some(len) => (Kind::Text, start + len),
                    None => {
                        // A syntax error. Do not scan this line again for it.
                        self.no_regex_before = start + rest.find(LINE_ENDS).unwrap_or(rest.len());
                        punct(1)
                    }
                }
            }
            _ if is_word(first) => {
                let number = first.is_ascii_digit();
                let end = rest
                    .find(|ch: char| !(is_word(ch) || number && ch == '.'))
                    .unwrap_or(rest.len());
                (Kind::Word, start + end)
            }
            _ => {
                let pair = ["=>", "++", "--", "??", "?."]
                    .into_iter()
                    .find(|pair| rest.starts_with(pair))
                    // `a?.5:1` is a ternary.
                    .filter(|pair| {
                        *pair != "?." || !rest[2..].starts_with(|ch: char| ch.is_ascii_digit())
                    });
                punct(pair.map_or(first.len_utf8(), str::len))
            }
        }
    }

    fn push(&mut self, kind: Kind, start: usize, end: usize) {
        let index = self.script.tokens.len();
        self.script.tokens.push(Token {
            text: &self.code[start..end],
            start,
            end,
            depth: self.levels.len() - 1,
            kind,
        });
        if &self.code[start..end] != ";"
            && let Some(statement) = self.script.statements.last_mut()
        {
            statement.tokens.end = index + 1;
        }
    }

    /// Read template text from `at` up to the closing `` ` `` or the next `${`.
    fn template(&mut self, start: usize, mut at: usize) {
        let mut open = false;
        while let Some(ch) = self.code[at..].chars().next() {
            at += ch.len_utf8();
            match ch {
                '\\' => at += self.code[at..].chars().next().map_or(0, char::len_utf8),
                '`' => break,
                '$' if self.code[at..].starts_with('{') => {
                    at += 1;
                    open = true;
                    break;
                }
                _ => {}
            }
        }
        self.at = at;
        self.push(Kind::Text, start, at);
        if open {
            self.open(Open::Template, After::Value);
        } else {
            self.follow(After::Value);
        }
    }

    fn follow(&mut self, after: After) {
        self.after = after;
        self.declares = false;
    }

    fn open(&mut self, open: Open, then: After) {
        self.levels.push(Level::new(open, then));
        self.follow(if open == Open::Statements {
            After::Statement
        } else {
            After::Operator
        });
    }

    /// Start a new statement when `text` cannot belong to the one before it.
    fn end_statement(&mut self, kind: Kind, text: &str, newline: bool) {
        if self.level().open != Open::Statements || text == ";" {
            return;
        }
        let in_do = self.level().in_do;
        let continues = matches!(text, "else" | "catch" | "finally") || text == "while" && in_do;
        let ended = match self.after {
            After::Statement => true,
            // JavaScript ends a statement at a line break only if the next
            // token cannot continue it.
            After::Value | After::Postfix | After::ArrowBody if newline => match kind {
                Kind::Word => !matches!(text, "in" | "instanceof"),
                Kind::Text => true,
                Kind::Punct => match text {
                    "{" | "~" => true,
                    "!" | "++" | "--" => !self.code[self.at..].starts_with('='),
                    "(" | "[" | "`" => self.after != After::Value,
                    "+" | "-" | "/" => self.after == After::ArrowBody,
                    _ => false,
                },
            },
            _ => false,
        };
        // A function's or a class's body may stand on the next line.
        let has_body_to_come = self.level().pending.is_some();
        let first = self.script.tokens.is_empty();
        if first || ended && !continues && !has_body_to_come {
            self.after = After::Statement;
            let level = self.level();
            level.ternaries = 0;
            level.in_do = false;
            if self.levels.len() == 1 {
                let index = self.script.tokens.len();
                self.script.statements.push(Statement {
                    tokens: index..index,
                });
            }
        }
    }

    fn word(&mut self, text: &str) {
        let declares = self.declares || matches!(self.after, After::Statement | After::Head);
        let index = self.script.tokens.len() - 1;
        if self.script.is_property(index) {
            return self.follow(After::Value);
        }
        let pending = match text {
            "if" | "for" | "with" | "switch" | "catch" => Some(Pending::Control),
            "while" if self.level().in_do => {
                self.level().in_do = false;
                Some(Pending::DoWhile)
            }
            "while" => Some(Pending::Control),
            "function" => Some(Pending::Function(declares)),
            "class" => Some(Pending::Class(declares)),
            _ => None,
        };
        if pending.is_some() {
            self.level().pending = pending;
        }
        match text {
            "else" | "try" | "finally" | "catch" => self.follow(After::Head),
            "do" => {
                self.level().in_do = true;
                self.follow(After::Head);
            }
            "async" | "export" | "default" => {
                self.follow(if text == "async" {
                    After::Value
                } else {
                    After::Operator
                });
                self.declares = declares;
            }
            "return" | "typeof" | "instanceof" | "in" | "of" | "new" | "delete" | "void"
            | "throw" | "case" | "await" | "yield" | "extends" | "const" | "let" | "var"
            | "import" | "function" | "class" => self.follow(After::Operator),
            _ => self.follow(After::Value),
        }
    }

    fn punct(&mut self, text: &str, newline: bool) {
        let pending = self.level().pending;
        match text {
            "(" => {
                let then = match pending {
                    Some(Pending::Control) => After::Head,
                    Some(Pending::DoWhile) => After::Statement,
                    _ => After::Value,
                };
                match pending {
                    Some(Pending::Control | Pending::DoWhile) => self.level().pending = None,
                    // Without a name it is an expression wherever it stands.
                    Some(Pending::Function(true)) if self.is_nameless_function() => {
                        self.level().pending = Some(Pending::Function(false));
                    }
                    _ => {}
                }
                self.open(Open::Values, then);
            }
            "[" => self.open(Open::Values, After::Value),
            "{" => self.brace(pending),
            ";" if self.level().open == Open::Statements => self.follow(After::Statement),
            "=>" => self.follow(After::Arrow),
            "++" | "--" if self.after == After::Value && !newline => self.follow(After::Postfix),
            "?" => {
                self.level().ternaries += 1;
                self.follow(After::Operator);
            }
            ":" => {
                let level = self.level();
                // The word before it was a key, as in `{ if: 1 }`.
                level.pending = None;
                let after = if level.ternaries > 0 || level.open != Open::Statements {
                    level.ternaries = level.ternaries.saturating_sub(1);
                    After::Operator
                } else {
                    After::Head
                };
                self.follow(after);
            }
            _ => self.follow(After::Operator),
        }
    }

    fn brace(&mut self, pending: Option<Pending>) {
        let end = |declaration| {
            if declaration {
                After::Statement
            } else {
                After::Value
            }
        };
        let in_values = self.level().open == Open::Values;
        self.level().pending = None;
        match (pending, self.after) {
            (Some(Pending::Function(declaration)), After::Value) => {
                self.open(Open::Statements, end(declaration));
            }
            (Some(Pending::Class(declaration)), _) => self.open(Open::Values, end(declaration)),
            (_, After::Arrow) => self.open(Open::Statements, After::ArrowBody),
            (_, After::Statement | After::Head) => self.open(Open::Statements, After::Statement),
            // A method.
            (_, After::Value) if in_values => self.open(Open::Statements, After::Value),
            _ => self.open(Open::Values, After::Value),
        }
    }

    /// Whether the `(` just read follows `function` or `function*`.
    fn is_nameless_function(&self) -> bool {
        let mut before = self.script.tokens.iter().rev().skip(1);
        match before.next() {
            Some(token) if token.text == "*" => {
                before.next().is_some_and(|token| token.text == "function")
            }
            Some(token) => token.text == "function",
            None => false,
        }
    }
}

impl Token<'_> {
    pub(super) fn is_word(&self) -> bool {
        self.kind == Kind::Word
    }
}
