//! Split from the former single file; see the parent module.

/// One block of the changelog Markdown document.
///
/// Slint's `StyledText` renders paragraphs, lists, emphasis, links and
/// inline code, but not headings or fenced code. The changelog is split
/// here so headings and code fences can use dedicated elements while
/// each body chunk keeps its Markdown structure (blank lines, list
/// indentation and hard breaks) for `StyledText::from_markdown`, with
/// soft source wrapping reflowed to the dialog width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading { level: u8, text: String },
    Body(String),
    Code(String),
    Rule,
}

fn markdown_plain_inline(text: &str) -> String {
    // Headings are rendered as plain Text. Keep their words readable if
    // a release title ever contains emphasis, inline code or a link.
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '`' | '*' | '~' => {}
            '_' => {
                // Preserve underscores inside identifiers such as
                // `sandbox_manager`; drop emphasis delimiters at edges.
                if out
                    .chars()
                    .last()
                    .map(|c| c.is_alphanumeric())
                    .unwrap_or(false)
                    && chars.peek().map(|c| c.is_alphanumeric()).unwrap_or(false)
                {
                    out.push('_');
                }
            }
            '[' => {
                let label: String = chars.by_ref().take_while(|c| *c != ']').collect();
                if chars.peek() == Some(&'(') {
                    let _ = chars.by_ref().take_while(|c| *c != ')').count();
                }
                out.push_str(&markdown_plain_inline(&label));
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            _ => out.push(ch),
        }
    }
    out.trim().to_string()
}

fn markdown_heading(line: &str) -> Option<(u8, String)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    Some((level as u8, markdown_plain_inline(text)))
}

fn markdown_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == marker).count();
    if count < 3 {
        return None;
    }
    // An info string on a backtick fence cannot itself contain backticks.
    if marker == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((marker, count))
}

fn markdown_rule(line: &str) -> bool {
    let trimmed = line.trim();
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(marker) = chars.next() else {
        return false;
    };
    matches!(marker, '-' | '*' | '_')
        && trimmed.chars().filter(|c| *c == marker).count() >= 3
        && chars.all(|c| c == marker)
}

fn markdown_list_item(line: &str) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 8 {
        return false;
    }
    let trimmed = line.trim_start();
    if matches!(trimmed.chars().next(), Some('-' | '*' | '+'))
        && trimmed[1..].starts_with([' ', '\t'])
    {
        return true;
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0
        && digits <= 9
        && trimmed[digits..].starts_with(['.', ')'])
        && trimmed[digits + 1..].starts_with([' ', '\t'])
}

/// Reflow soft-wrapped source lines before handing a body chunk to
/// Slint. Its renderer preserves authored line breaks, so a changelog
/// wrapped at 72 columns would otherwise stay narrow inside a wide
/// dialog. Paragraph breaks, list-item boundaries and explicit hard
/// breaks (two trailing spaces or a trailing backslash) are preserved.
fn normalize_markdown_body(lines: &[String]) -> String {
    let mut output: Vec<String> = Vec::new();
    let mut current: Option<String> = None;

    let flush = |output: &mut Vec<String>, current: &mut Option<String>| {
        if let Some(line) = current.take() {
            output.push(line);
        }
    };

    for line in lines {
        if line.trim().is_empty() {
            flush(&mut output, &mut current);
            if output.last().map(|l| !l.is_empty()).unwrap_or(false) {
                output.push(String::new());
            }
            continue;
        }

        let hard_break = line.ends_with("  ") || line.trim_end().ends_with('\\');
        let content = line.trim_end().trim_end_matches('\\').trim_end();
        let indented_code = line.starts_with("    ") || line.starts_with('\t');
        let standalone = indented_code
            || content.trim_start().starts_with('|')
            || content.trim_start().starts_with('>');

        if markdown_list_item(line) || standalone {
            flush(&mut output, &mut current);
            current = Some(if standalone {
                line.clone()
            } else {
                content.to_string()
            });
        } else if let Some(existing) = &mut current {
            if !existing.ends_with(' ') {
                existing.push(' ');
            }
            existing.push_str(content.trim());
        } else {
            current = Some(content.trim().to_string());
        }

        if hard_break {
            if let Some(existing) = &mut current {
                existing.push_str("  ");
            }
            flush(&mut output, &mut current);
        }
    }
    flush(&mut output, &mut current);
    while output.first().map(|l| l.is_empty()).unwrap_or(false) {
        output.remove(0);
    }
    while output.last().map(|l| l.is_empty()).unwrap_or(false) {
        output.pop();
    }
    output.join("\n")
}

fn flush_markdown_body(blocks: &mut Vec<MarkdownBlock>, body: &mut Vec<String>) {
    let normalized = normalize_markdown_body(body);
    if !normalized.is_empty() {
        blocks.push(MarkdownBlock::Body(normalized));
    }
    body.clear();
}

/// Split changelog Markdown into heading, body, fenced-code and rule
/// blocks. Soft-wrapped body lines are reflowed; paragraph breaks,
/// list-item boundaries and trailing-space hard breaks are preserved.
pub fn parse_markdown_blocks(markdown: &str) -> Vec<MarkdownBlock> {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut blocks = Vec::new();
    let mut body: Vec<String> = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];

        if let Some((marker, opening_count)) = markdown_fence(line) {
            flush_markdown_body(&mut blocks, &mut body);
            i += 1;
            let mut code: Vec<&str> = Vec::new();
            while i < lines.len() {
                if let Some((closing_marker, closing_count)) = markdown_fence(lines[i]) {
                    if closing_marker == marker && closing_count >= opening_count {
                        break;
                    }
                }
                code.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1; // closing fence
            }
            while code.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
                code.pop();
            }
            blocks.push(MarkdownBlock::Code(code.join("\n")));
            continue;
        }

        if let Some((level, text)) = markdown_heading(line) {
            flush_markdown_body(&mut blocks, &mut body);
            blocks.push(MarkdownBlock::Heading { level, text });
            i += 1;
            continue;
        }

        // Setext headings (title underlined with === or ---). A --- line
        // after a blank line remains a thematic break below.
        if !line.trim().is_empty() && i + 1 < lines.len() {
            let underline = lines[i + 1].trim();
            let level = if !underline.is_empty() && underline.chars().all(|c| c == '=') {
                Some(1)
            } else if underline.len() >= 3 && underline.chars().all(|c| c == '-') {
                Some(2)
            } else {
                None
            };
            if let Some(level) = level {
                flush_markdown_body(&mut blocks, &mut body);
                blocks.push(MarkdownBlock::Heading {
                    level,
                    text: markdown_plain_inline(line.trim()),
                });
                i += 2;
                continue;
            }
        }

        if markdown_rule(line) {
            flush_markdown_body(&mut blocks, &mut body);
            blocks.push(MarkdownBlock::Rule);
            i += 1;
            continue;
        }

        body.push(line.to_string());
        i += 1;
    }
    flush_markdown_body(&mut blocks, &mut body);
    blocks
}
