//! The agent memory file: one Markdown document per agent that the human can
//! read and edit directly — memory as a file, not a black box.
//!
//! The document is generated from the `memories` table and parsed back into
//! the same entries, so an edit is a normal diff: unchanged lines are left
//! alone, changed lines update in place, new lines are added and removed
//! lines are deleted. Each entry carries its id in an HTML comment, which
//! renders invisibly but lets the parser match a line to its row.

use crate::models::MEMORY_KINDS;

/// One line of the file: an id when it exists, `None` for a new entry.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileEntry {
    pub id: Option<i64>,
    pub kind: String,
    pub content: String,
    pub tags: Vec<String>,
}

const ID_MARKER_OPEN: &str = "<!-- id:";
const TAGS_MARKER_OPEN: &str = "<!-- tags:";
const DEFAULT_KIND: &str = "fakta";

fn section_title(kind: &str) -> &'static str {
    match kind {
        "keputusan" => "Decisions",
        "preferensi" => "Preferences",
        _ => "Facts",
    }
}

/// Legacy Indonesian section headings that older memory files may still use;
/// `parse` keeps accepting them so existing drafts do not break.
fn legacy_section_title(kind: &str) -> &'static str {
    match kind {
        "keputusan" => "Keputusan",
        "preferensi" => "Preferensi",
        _ => "Fakta",
    }
}

/// Render the whole file for one agent. Entries are grouped by kind in the
/// documented order, and every line ends with its hidden id marker.
pub fn render(agent_handle: &str, rows: &[FileEntry]) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Memory @{agent_handle}\n\n"));
    out.push_str(
        "> This file is the agent's memory. Edit the lines, then save: changed \
         lines are updated, new lines are added, deleted lines are removed \
         from memory. Do not delete the `<!-- id: N -->` and \
         `<!-- tags: [...] -->` markers. Write one memory per line; a new \
         line inside one is written as `\\n`.\n",
    );
    for kind in MEMORY_KINDS {
        let entries: Vec<&FileEntry> = rows.iter().filter(|e| e.kind == *kind).collect();
        if entries.is_empty() {
            continue;
        }
        out.push_str(&format!("\n## {}\n\n", section_title(kind)));
        for entry in entries {
            out.push_str(&render_line(entry));
            out.push('\n');
        }
    }
    out
}

fn render_line(entry: &FileEntry) -> String {
    let mut line = String::from("- ");
    line.push_str(&escape_content(&entry.content));
    if let Some(id) = entry.id {
        line.push_str(&format!(" <!-- id: {id} -->"));
    }
    if !entry.tags.is_empty() {
        let json = serde_json::to_string(&entry.tags).unwrap_or_else(|_| "[]".to_string());
        line.push_str(&format!(
            " {TAGS_MARKER_OPEN} {} -->",
            escape_content(&json)
        ));
    }
    line
}

/// Parse the document back into entries. Every `- ` line is an entry;
/// `## <section>` picks the kind. Blank lines and the header are ignored.
pub fn parse(markdown: &str) -> Result<Vec<FileEntry>, String> {
    let mut entries = Vec::new();
    let mut kind = DEFAULT_KIND.to_string();
    for (index, raw) in markdown.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.trim();
        if let Some(heading) = line.strip_prefix("## ") {
            let title = heading.trim().to_lowercase();
            let matched = MEMORY_KINDS
                .iter()
                .find(|candidate| {
                    candidate.eq_ignore_ascii_case(&title)
                        || section_title(candidate).to_lowercase() == title
                        || legacy_section_title(candidate).to_lowercase() == title
                })
                .ok_or_else(|| {
                    format!(
                        "line {line_no}: unknown section '{heading}' (use Facts, Decisions or Preferences)"
                    )
                })?;
            kind = matched.to_string();
            continue;
        }
        let Some(body) = line.strip_prefix("- ") else {
            continue;
        };
        let (body, marker_tags) = match split_tags_marker(body) {
            Ok(pair) => pair,
            Err(err) => return Err(format!("line {line_no}: {err}")),
        };
        let (body, id) = match split_id_marker(body) {
            Ok(pair) => pair,
            Err(err) => return Err(format!("line {line_no}: {err}")),
        };
        let (body, legacy_tags) = split_tags(body);
        let tags = match marker_tags {
            Some(tags) => tags,
            None => legacy_tags,
        };
        let content = unescape_content(body.trim());
        if content.trim().is_empty() {
            return Err(format!("line {line_no}: memory line has no text"));
        }
        entries.push(FileEntry {
            id,
            kind: kind.clone(),
            content,
            tags,
        });
    }
    Ok(entries)
}

/// Split a trailing `<!-- id: N -->` marker off a line.
fn split_id_marker(line: &str) -> Result<(&str, Option<i64>), String> {
    let Some(start) = line.rfind(ID_MARKER_OPEN) else {
        return Ok((line, None));
    };
    let tail = &line[start + ID_MARKER_OPEN.len()..];
    let Some(end) = tail.find("-->") else {
        return Ok((line, None));
    };
    let raw_id = tail[..end].trim();
    let id: i64 = raw_id
        .parse()
        .map_err(|_| format!("id marker '{raw_id}' is not a number"))?;
    if start > 0 && line[..start].trim().is_empty() {
        return Err("memory line has no text before its id marker".to_string());
    }
    Ok((&line[..start], Some(id)))
}

/// Split a trailing `<!-- tags: ["a","b"] -->` marker off a line.
fn split_tags_marker(line: &str) -> Result<(&str, Option<Vec<String>>), String> {
    let Some(start) = line.rfind(TAGS_MARKER_OPEN) else {
        return Ok((line, None));
    };
    let tail = &line[start + TAGS_MARKER_OPEN.len()..];
    let Some(end) = tail.find("-->") else {
        return Ok((line, None));
    };
    if !tail[end + 3..].trim().is_empty() {
        return Ok((line, None));
    }
    let raw = unescape_content(tail[..end].trim());
    let tags: Vec<String> = serde_json::from_str(&raw)
        .map_err(|_| "tags marker is not a JSON list of strings".to_string())?;
    Ok((&line[..start], Some(tags)))
}

/// Escape a memory's text so one entry always fits on one line and can never
/// be mistaken for markup, the view header or another entry's marker.
fn escape_content(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, ch) in text.chars().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '[' if index == 0 => out.push_str("\\["),
            other => out.push(other),
        }
    }
    out
}

fn unescape_content(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch == '&' {
            let rest = chars.peek().map(|(index, _)| &text[*index..]).unwrap_or("");
            if rest.starts_with("lt;") {
                for _ in 0..3 {
                    chars.next();
                }
                out.push('<');
                continue;
            }
            if rest.starts_with("amp;") {
                for _ in 0..4 {
                    chars.next();
                }
                out.push('&');
                continue;
            }
            if rest.starts_with("gt;") {
                for _ in 0..3 {
                    chars.next();
                }
                out.push('>');
                continue;
            }
            out.push('&');
            continue;
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next().map(|(_, c)| c) {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('[') => out.push('['),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Split a leading `[tags: a, b] ` prefix off a line. Kept for files written
/// before tags moved into the hidden marker.
fn split_tags(line: &str) -> (&str, Vec<String>) {
    let Some(rest) = line.trim_start().strip_prefix('[') else {
        return (line, Vec::new());
    };
    let Some(close) = rest.find(']') else {
        return (line, Vec::new());
    };
    let inner = &rest[..close];
    let Some(list) = inner.trim().strip_prefix("tags:") else {
        return (line, Vec::new());
    };
    let tags: Vec<String> = list
        .split(',')
        .map(|tag| tag.trim().to_string())
        .filter(|tag| !tag.is_empty())
        .collect();
    let after = rest[close + 1..].trim_start();
    (after, tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: Option<i64>, kind: &str, content: &str, tags: &[&str]) -> FileEntry {
        FileEntry {
            id,
            kind: kind.to_string(),
            content: content.to_string(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
        }
    }

    #[test]
    fn render_then_parse_roundtrips_every_field() {
        let rows = vec![
            entry(Some(1), "fakta", "CI uses rust 1.100", &["ci", "rust"]),
            entry(Some(2), "keputusan", "uses SQLite", &[]),
            entry(Some(3), "preferensi", "answer briefly", &["style"]),
        ];
        let markdown = render("cat", &rows);
        assert!(markdown.starts_with("# Memory @cat\n"));
        assert!(markdown.contains("## Decisions"));
        assert_eq!(parse(&markdown).unwrap(), rows);
    }

    #[test]
    fn a_new_line_parses_as_an_addition() {
        let parsed = parse("- new agent without an id\n").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, None);
        assert_eq!(parsed[0].kind, "fakta");
        assert_eq!(parsed[0].content, "new agent without an id");
    }

    #[test]
    fn english_or_indonesian_section_names_are_accepted() {
        assert_eq!(parse("## fakta\n- a\n").unwrap()[0].kind, "fakta");
        assert_eq!(parse("## Preferensi\n- a\n").unwrap()[0].kind, "preferensi");
    }

    #[test]
    fn unknown_sections_and_broken_markers_are_errors() {
        assert!(parse("## random\n- a\n")
            .unwrap_err()
            .contains("unknown section"));
        assert!(parse("- a <!-- id: x -->\n")
            .unwrap_err()
            .contains("not a number"));
    }

    #[test]
    fn prose_and_blank_lines_are_not_entries() {
        let doc = "# Memory @cat\n\n> a note\n\n## Facts\n\n- one\n";
        let parsed = parse(doc).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].content, "one");
    }

    #[test]
    fn inline_brackets_that_are_not_tags_survive_untouched() {
        assert_eq!(
            parse("- see [docs](x)\n").unwrap()[0].content,
            "see [docs](x)"
        );
        assert_eq!(parse("[note] not a memory line\n").unwrap().len(), 0);
    }

    #[test]
    fn multiline_content_and_marker_lookalikes_roundtrip() {
        let rows = vec![
            entry(
                Some(4),
                "fakta",
                "line one\nline two <!-- id: 99 -->\n[tags: fake]",
                &["a,b", "kutip \"x\"", "kurung ]"],
            ),
            entry(None, "keputusan", "backslash \\ and <b>html</b>", &[]),
        ];
        let markdown = render("cat", &rows);
        let parsed = parse(&markdown).unwrap();
        assert_eq!(parsed, rows);
        assert_eq!(markdown.matches("<!-- id: 4 -->").count(), 1);
        assert!(!markdown.contains("<!-- id: 99 -->"));
    }

    #[test]
    fn legacy_tag_prefix_still_parses() {
        let parsed = parse("## Facts\n- [tags: ci, rust] CI green\n").unwrap();
        assert_eq!(parsed[0].tags, vec!["ci", "rust"]);
        assert_eq!(parsed[0].content, "CI green");
    }

    #[test]
    fn a_new_line_can_carry_tags() {
        let parsed = parse("- added with tags <!-- tags: [\"new\"] -->\n").unwrap();
        assert_eq!(parsed[0].id, None);
        assert_eq!(parsed[0].tags, vec!["new"]);
        assert_eq!(parsed[0].content, "added with tags");
    }

    #[test]
    fn broken_tags_marker_is_an_error() {
        let err = parse("- a <!-- tags: not json -->\n").unwrap_err();
        assert!(err.contains("JSON list"), "unexpected: {err}");
    }
}
