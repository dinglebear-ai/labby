//! Searching inside stored documents instead of only their names.

use super::*;

pub(super) const IN_PARAM: ParamSpec = ParamSpec {
    name: "in",
    ty: "name|content",
    required: false,
    description: "Where to look: name (default) matches part of the display name; content matches the text of stored documents, every word of the query as the start of a word, and adds a snippet to each file",
};

/// Longest excerpt a content match carries.
const SNIPPET_CHARS: usize = 200;

/// What `stash.search` matches the query against.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SearchIn {
    Name,
    Content,
}

impl SearchIn {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, ToolError> {
        match raw {
            None | Some("name") => Ok(Self::Name),
            Some("content") => Ok(Self::Content),
            Some(_) => Err(invalid_because("in", "must be name or content")),
        }
    }
}

/// The query as an FTS5 expression: every word must begin a word of the text.
/// Each word is quoted, so nothing in it is read as search syntax. `None`
/// when the query holds nothing a text could match.
pub(super) fn match_expression(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .map(|term| {
            let term: String = term.chars().filter(|c| !c.is_control()).collect();
            format!("\"{}\"*", term.replace('"', "\"\""))
        })
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// A stored excerpt as plain text on one line, at most `SNIPPET_CHARS` long.
pub(super) fn excerpt(raw: &str) -> String {
    let mut plain = String::new();
    for word in raw
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
    {
        if !plain.is_empty() {
            plain.push(' ');
        }
        plain.push_str(word);
    }
    if plain.chars().count() > SNIPPET_CHARS {
        plain = plain.chars().take(SNIPPET_CHARS - 1).chain(['…']).collect();
    }
    plain
}

impl FileStashService {
    /// Search the caller's files by name, or inside the documents among them.
    pub(crate) async fn search_in_folder(
        &self,
        principal: &PrincipalId,
        query: &str,
        within: SearchIn,
        cursor: Option<&str>,
        limit: Option<usize>,
        folder: Option<&str>,
    ) -> Result<FilePage, ToolError> {
        if within == SearchIn::Name {
            return self
                .list_in_folder(principal, Some(query), cursor, limit, folder)
                .await;
        }
        // An empty query is only a query that can match nothing.
        if query.len() > self.max_query_bytes {
            return Err(invalid("query"));
        }
        let limit = validated_limit(limit, self.page_limit)?;
        let cursor = cursor.map(parse_cursor).transpose()?;
        let folder = folder.map(normalize_folder).transpose()?;
        let (store, _) = self.stores().await?;
        let Some(terms) = match_expression(query) else {
            return Ok(FilePage {
                files: Vec::new(),
                next_cursor: None,
            });
        };
        let mut rows = store
            .search_text(
                principal.as_str().to_owned(),
                cursor,
                limit + 1,
                folder,
                terms,
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?;
        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            rows.last().map(|(file, _)| cursor_for(file))
        } else {
            None
        };
        Ok(FilePage {
            files: rows
                .into_iter()
                .map(|(file, snippet)| FileView {
                    snippet: Some(excerpt(&snippet)),
                    ..file.into()
                })
                .collect(),
            next_cursor,
        })
    }
}

#[cfg(test)]
mod tests;
