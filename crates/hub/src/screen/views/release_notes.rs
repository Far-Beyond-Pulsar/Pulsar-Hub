//! Splits a release's Markdown body into the blocks the Install Engine modal
//! draws itself: `<details>` sections (closed until asked for), standalone
//! images (sized to the pane instead of their pixel size) and the Markdown
//! around them.

#[derive(Debug, Clone, PartialEq)]
pub enum NoteBlock {
    Markdown(String),
    Image {
        url: String,
        /// Width over height, when the notes state both.
        aspect: Option<f32>,
    },
    Details {
        summary: String,
        blocks: Vec<NoteBlock>,
    },
}

pub fn parse_notes(body: &str) -> Vec<NoteBlock> {
    let lines: Vec<&str> = body.lines().collect();
    parse_lines(&lines)
}

fn parse_lines(lines: &[&str]) -> Vec<NoteBlock> {
    let mut blocks = Vec::new();
    let mut markdown: Vec<&str> = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if track_fence(&mut fence, trimmed) {
            markdown.push(line);
            i += 1;
            continue;
        }
        if starts_tag(trimmed, "<details") {
            if let Some((end, summary, inner)) = take_details(lines, i) {
                flush(&mut markdown, &mut blocks);
                let inner: Vec<&str> = inner.iter().map(String::as_str).collect();
                blocks.push(NoteBlock::Details {
                    summary,
                    blocks: parse_lines(&inner),
                });
                i = end + 1;
                continue;
            }
        }
        if let Some(image) = standalone_image(line) {
            flush(&mut markdown, &mut blocks);
            blocks.push(image);
            i += 1;
            continue;
        }
        markdown.push(line);
        i += 1;
    }
    flush(&mut markdown, &mut blocks);
    blocks
}

fn flush(markdown: &mut Vec<&str>, blocks: &mut Vec<NoteBlock>) {
    let text = markdown.join("\n");
    markdown.clear();
    if !text.trim().is_empty() {
        blocks.push(NoteBlock::Markdown(text.trim_matches('\n').to_string()));
    }
}

#[derive(Clone, Copy)]
struct Fence {
    marker: char,
    len: usize,
}

/// Updates the code fence state with `trimmed`; true when the line belongs to
/// a fenced block, its delimiters included.
fn track_fence(fence: &mut Option<Fence>, trimmed: &str) -> bool {
    let marker = trimmed.chars().next().unwrap_or(' ');
    let len = trimmed.chars().take_while(|c| *c == marker).count();
    let is_delimiter = matches!(marker, '`' | '~') && len >= 3;
    match *fence {
        Some(open) => {
            if is_delimiter
                && marker == open.marker
                && len >= open.len
                && trimmed[len..].trim().is_empty()
            {
                *fence = None;
            }
            true
        }
        None if is_delimiter => {
            *fence = Some(Fence { marker, len });
            true
        }
        None => false,
    }
}

fn starts_tag(trimmed: &str, tag: &str) -> bool {
    let Some(head) = trimmed.get(..tag.len()) else {
        return false;
    };
    head.eq_ignore_ascii_case(tag)
        && trimmed[tag.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '>')
}

/// The `<details>` section opening at `lines[start]`: its last line, its
/// summary and the lines between. `None` when it is never closed.
fn take_details(lines: &[&str], start: usize) -> Option<(usize, String, Vec<String>)> {
    let mut depth = 0usize;
    let mut fence: Option<Fence> = None;
    let mut inner: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate().skip(start) {
        let mut text = line.to_string();
        if !track_fence(&mut fence, line.trim()) {
            let lower = line.to_ascii_lowercase();
            let opens = lower.matches("<details").count();
            let closes = lower.matches("</details>").count();
            if i == start {
                // Drop the opening tag itself.
                let after = line.find('>').map(|at| &line[at + 1..]).unwrap_or("");
                text = after.to_string();
            }
            depth += opens;
            if closes >= depth {
                if let Some(at) = text.to_ascii_lowercase().rfind("</details>") {
                    text.truncate(at);
                }
                inner.push(text);
                let (summary, inner) = split_summary(inner);
                return Some((i, summary, inner));
            }
            depth -= closes;
        }
        inner.push(text);
    }
    None
}

fn split_summary(mut inner: Vec<String>) -> (String, Vec<String>) {
    let joined = inner.join("\n");
    let lower = joined.to_ascii_lowercase();
    if let (Some(open), Some(close)) = (lower.find("<summary>"), lower.find("</summary>")) {
        // Only a summary that leads the section is this section's own.
        if open < close && joined[..open].trim().is_empty() {
            let summary = strip_tags(&joined[open + "<summary>".len()..close]);
            inner = joined[close + "</summary>".len()..]
                .lines()
                .map(str::to_string)
                .collect();
            if !summary.is_empty() {
                return (summary, inner);
            }
        }
    }
    ("Details".to_string(), inner)
}

fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A line that is nothing but one image, as GitHub writes pasted screenshots.
fn standalone_image(line: &str) -> Option<NoteBlock> {
    // Indented lines belong to a list item or an indented code block.
    if line.starts_with("    ") || line.starts_with('\t') {
        return None;
    }
    let trimmed = line.trim();
    if starts_tag(trimmed, "<img") {
        if trimmed.find('>') != Some(trimmed.len() - 1) {
            return None;
        }
        let url = web_url(attribute(trimmed, "src")?)?;
        let size = |name| attribute(trimmed, name)?.parse::<f32>().ok();
        let aspect = match (size("width"), size("height")) {
            (Some(width), Some(height)) if width > 0. && height > 0. => Some(width / height),
            _ => None,
        };
        return Some(NoteBlock::Image { url, aspect });
    }
    if let Some(rest) = trimmed.strip_prefix("![") {
        let (_, target) = rest.split_once("](")?;
        let target = target.strip_suffix(')')?;
        if target.contains(')') {
            return None;
        }
        let url = web_url(target.split_whitespace().next()?)?;
        return Some(NoteBlock::Image { url, aspect: None });
    }
    None
}

fn web_url(url: &str) -> Option<String> {
    (url.starts_with("https://") || url.starts_with("http://")).then(|| url.to_string())
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let start = tag.to_ascii_lowercase().find(&needle)? + needle.len();
    let len = tag[start..].find('"')?;
    Some(&tag[start..start + len])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn markdown(text: &str) -> NoteBlock {
        NoteBlock::Markdown(text.to_string())
    }

    #[test]
    fn pasted_screenshots_become_sized_images() {
        let body = "## Shots\n\n<img width=\"3000\" height=\"1000\" alt=\"image\" \
                    src=\"https://example.com/a\" />\n\n![b](https://example.com/b)\n\ntext";
        assert_eq!(
            parse_notes(body),
            vec![
                markdown("## Shots"),
                NoteBlock::Image {
                    url: "https://example.com/a".into(),
                    aspect: Some(3.0),
                },
                NoteBlock::Image {
                    url: "https://example.com/b".into(),
                    aspect: None,
                },
                markdown("text"),
            ]
        );
    }

    #[test]
    fn a_details_section_is_split_out_with_its_summary() {
        let body = "before\r\n\r\n<details>\r\n<summary>Security <b>Audit</b></summary>\r\n\r\n\
                    ```text\r\n</details>\r\n<img src=\"https://example.com/x\">\r\n```\r\n\r\n\
                    </details>\r\nafter";
        assert_eq!(
            parse_notes(body),
            vec![
                markdown("before"),
                NoteBlock::Details {
                    summary: "Security Audit".into(),
                    blocks: vec![markdown(
                        "```text\n</details>\n<img src=\"https://example.com/x\">\n```"
                    )],
                },
                markdown("after"),
            ]
        );
    }

    #[test]
    fn nested_and_one_line_details_close_where_they_should() {
        let body = "<details><summary>Outer</summary>\n<details>\n<summary>Inner</summary>\n\
                    deep\n</details>\n</details>\n<details><summary>One</summary>line</details>";
        assert_eq!(
            parse_notes(body),
            vec![
                NoteBlock::Details {
                    summary: "Outer".into(),
                    blocks: vec![NoteBlock::Details {
                        summary: "Inner".into(),
                        blocks: vec![markdown("deep")],
                    }],
                },
                NoteBlock::Details {
                    summary: "One".into(),
                    blocks: vec![markdown("line")],
                },
            ]
        );
    }

    #[test]
    fn unclosed_details_and_inline_images_stay_markdown() {
        let body = "<details>\nopen forever\n\n- see ![x](https://example.com/x) here";
        assert_eq!(parse_notes(body), vec![markdown(body)]);
    }
}
