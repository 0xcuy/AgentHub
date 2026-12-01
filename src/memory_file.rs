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
const DEFAULT_KIND: &str = "fakta";

fn section_title(kind: &str) -> &'static str {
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
    out.push_str(&format!("# Memori @{agent_handle}\n\n"));
    out.push_str(
        "> File ini adalah memori agent. Sunting barisnya lalu simpan: baris \
         yang diubah diperbarui, baris baru ditambahkan, baris yang dihapus \
         dihapus dari memori. Jangan hapus penanda `<!-- id: N -->`.\n",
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
    if !entry.tags.is_empty() {
        line.push_str(&format!("[tags: {}] ", entry.tags.join(", ")));
    }
    line.push_str(&entry.content);
    if let Some(id) = entry.id {
        line.push_str(&format!(" <!-- id: {id} -->"));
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
                })
                .ok_or_else(|| {
                    format!(
                        "line {line_no}: unknown section '{heading}' (use Fakta, Keputusan or Preferensi)"
                    )
                })?;
            kind = matched.to_string();
            continue;
        }
        let Some(body) = line.strip_prefix("- ") else {
            continue;
        };
        let (body, id) = match split_id_marker(body) {
            Ok(pair) => pair,
            Err(err) => return Err(format!("line {line_no}: {err}")),
        };
        let (body, tags) = split_tags(body);
        let content = body.trim().to_string();
        if content.is_empty() {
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

/// Split a leading `[tags: a, b] ` prefix off a line.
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
            entry(Some(1), "fakta", "CI memakai rust 1.100", &["ci", "rust"]),
            entry(Some(2), "keputusan", "pakai SQLite", &[]),
            entry(Some(3), "preferensi", "jawab singkat", &["gaya"]),
        ];
        let markdown = render("cat", &rows);
        assert!(markdown.starts_with("# Memori @cat\n"));
        assert!(markdown.contains("## Keputusan"));
        assert_eq!(parse(&markdown).unwrap(), rows);
    }

    #[test]
    fn a_new_line_parses_as_an_addition() {
        let parsed = parse("- agent baru tanpa id\n").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, None);
        assert_eq!(parsed[0].kind, "fakta");
        assert_eq!(parsed[0].content, "agent baru tanpa id");
    }

    #[test]
    fn english_or_indonesian_section_names_are_accepted() {
        assert_eq!(parse("## fakta\n- a\n").unwrap()[0].kind, "fakta");
        assert_eq!(parse("## Preferensi\n- a\n").unwrap()[0].kind, "preferensi");
    }

    #[test]
    fn unknown_sections_and_broken_markers_are_errors() {
        assert!(parse("## acak\n- a\n")
            .unwrap_err()
            .contains("unknown section"));
        assert!(parse("- a <!-- id: x -->\n")
            .unwrap_err()
            .contains("not a number"));
    }

    #[test]
    fn prose_and_blank_lines_are_not_entries() {
        let doc = "# Memori @cat\n\n> catatan\n\n## Fakta\n\n- satu\n";
        let parsed = parse(doc).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].content, "satu");
    }

    #[test]
    fn inline_brackets_that_are_not_tags_survive_untouched() {
        assert_eq!(
            parse("- lihat [docs](x)\n").unwrap()[0].content,
            "lihat [docs](x)"
        );
        assert_eq!(parse("[catatan] bukan baris memori\n").unwrap().len(), 0);
    }
}
