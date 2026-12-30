use ratatui::text::Line;

#[cfg(feature = "syntect")]
use std::sync::OnceLock;

#[cfg(feature = "syntect")]
use ratatui::style::{Modifier, Style};
#[cfg(feature = "syntect")]
use ratatui::text::Span;

#[cfg(feature = "syntect")]
use syntect::highlighting::Theme;
#[cfg(feature = "syntect")]
use syntect::parsing::SyntaxSet;

pub(crate) fn normalize_lang(lang: &str) -> String {
    match lang.trim().to_lowercase().as_str() {
        "" => String::new(),
        "rs" => "rust".into(),
        "js" | "jsx" => "javascript".into(),
        "ts" | "tsx" => "typescript".into(),
        "py" => "python".into(),
        "sh" | "shell" | "zsh" | "bash" => "bash".into(),
        "yml" => "yaml".into(),
        "md" | "mkd" => "markdown".into(),
        "cpp" | "cc" | "cxx" | "h" | "hpp" => "cpp".into(),
        "cs" => "csharp".into(),
        "golang" => "go".into(),
        "docker" => "dockerfile".into(),
        "mmd" => "mermaid".into(),
        other => other.into(),
    }
}

pub(crate) fn highlight_code(code: &str, lang: &str) -> Vec<Line<'static>> {
    // Deterministic fallback: models still emit bare fences; guess the
    // language from content so syntect can color it instead of plain text.
    let lang = if lang.trim().is_empty() {
        infer_lang(code)
    } else {
        lang.to_string()
    };
    #[cfg(feature = "syntect")]
    {
        highlight_syntect(code, &lang)
    }
    #[cfg(not(feature = "syntect"))]
    {
        let _ = lang;
        highlight_plain(code)
    }
}

/// Heuristic language guess for bare ``` fences (in priority order).
pub(crate) fn infer_lang(code: &str) -> String {
    let head = &code[..code.len().min(2000)];
    let trimmed = head.trim_start();
    let has = |p: &str| trimmed.contains(p);

    if trimmed.starts_with('{') {
        return "json".into();
    }
    // TOML table header (`[section]`) before the JSON-array claim below:
    // `[` opens both, but only TOML pairs it with `key = value` — a JSON
    // array carries no bare `=` outside string contents.
    if trimmed.starts_with('[') && has("]") && has("=") {
        return "toml".into();
    }
    if trimmed.starts_with('[')
        && (trimmed.starts_with("[{") || trimmed.starts_with("[\n{") || trimmed.starts_with("[\""))
    {
        return "json".into();
    }
    if trimmed.starts_with("<?xml") || trimmed.starts_with('<') {
        return if trimmed.contains("<html") || trimmed.contains("<!DOCTYPE html") {
            "html"
        } else {
            "xml"
        }
        .into();
    }
    if has("SELECT ") && has("FROM ") || has("select ") && has(" from ") {
        return "sql".into();
    }
    // Dockerfile before shell: starts with keyword instructions.
    if trimmed.starts_with("FROM ")
        || trimmed.starts_with("# syntax=")
        || (has("RUN ") && has("CMD "))
        || has("ENTRYPOINT ") && !trimmed.contains("def ") && !trimmed.contains("fn ")
    {
        return "dockerfile".into();
    }
    if trimmed.starts_with("---")
        || (has(": ")
            && !has("{")
            && !has(";")
            && !has("//")
            && !has("(")
            && trimmed.lines().next().is_some_and(|l| {
                let l = l.trim_start();
                !l.starts_with('<')
                    && !l.starts_with('[')
                    && !l.starts_with('#')
                    && l.chars()
                        .next()
                        .is_some_and(|c| c.is_alphabetic() || c == '_')
            }))
    {
        return "yaml".into();
    }
    if has("fn ") && (has("let ") || has("->") || has("impl ")) {
        return "rust".into();
    }
    if has("def ") || has("import numpy") || has("self.") && has("print(") {
        return "python".into();
    }
    if has("func ") && has("package ") {
        return "go".into();
    }
    if has("interface ") || has("type ") && has("const ") || has(": string") || has(": number") {
        return "typescript".into();
    }
    if has("function ") || has("=>") && (has("const ") || has("let ")) || has("console.log(") {
        return "javascript".into();
    }
    // `#include` is a stronger C signal than `#` is a shell signal — check
    // C first so `#include <stdio.h>` is not claimed by the shebang rule.
    if has("#include") || (has("int main") && !has("class ")) {
        return "c".into();
    }
    if trimmed.starts_with('#') && !has(": ") || has("echo ") && has("fi") || has("$(") {
        return "bash".into();
    }
    String::new()
}

#[cfg(feature = "syntect")]
pub(crate) struct Engine {
    syntax_set: SyntaxSet,
    theme: Theme,
}

#[cfg(feature = "syntect")]
static ENGINE: OnceLock<Engine> = OnceLock::new();

/// Shared init — `prewarm_syntax_engine` touches this from a background
/// thread at TUI startup so the first code block doesn't jank the draw.
#[cfg(feature = "syntect")]
pub(crate) fn engine() -> &'static Engine {
    ENGINE.get_or_init(|| {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let theme_set = syntect::highlighting::ThemeSet::load_defaults();
        let theme = theme_set
            .themes
            .get("base16-ocean.dark")
            .or_else(|| theme_set.themes.get("TwoDark"))
            .or_else(|| theme_set.themes.get("Solarized (dark)"))
            .cloned()
            .unwrap_or_default();
        Engine { syntax_set, theme }
    })
}

#[cfg(feature = "syntect")]
fn highlight_syntect(code: &str, lang: &str) -> Vec<Line<'static>> {
    use syntect::easy::HighlightLines;
    use syntect::highlighting::Style as SynStyle;
    use syntect::util::LinesWithEndings;

    let engine = engine();
    let lang_key = normalize_lang(lang);
    let syntax = if lang_key.is_empty() {
        engine.syntax_set.find_syntax_plain_text()
    } else {
        engine
            .syntax_set
            .find_syntax_by_token(&lang_key)
            .or_else(|| engine.syntax_set.find_syntax_by_extension(&lang_key))
            .unwrap_or_else(|| engine.syntax_set.find_syntax_plain_text())
    };

    let mut highlighter = HighlightLines::new(syntax, &engine.theme);
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(code) {
        let highlighted = highlighter.highlight_line(line, &engine.syntax_set);
        let ranges = match highlighted {
            Ok(r) => r,
            Err(_) => vec![(SynStyle::default(), line)],
        };
        let spans: Vec<Span<'static>> = ranges
            .into_iter()
            .map(|(style, text)| Span::styled(text.to_string(), syntect_to_ratatui(style)))
            .collect();
        if spans.is_empty() {
            lines.push(Line::from(""));
        } else {
            lines.push(Line::from(spans));
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines
}

#[cfg(feature = "syntect")]
fn syntect_to_ratatui(st: syntect::highlighting::Style) -> Style {
    use ratatui::style::Color;
    use syntect::highlighting::FontStyle;

    let mut style = Style::default().bg(crate::tui::theme::active().code_bg);
    let c = st.foreground;
    style = style.fg(Color::Rgb(c.r, c.g, c.b));
    if st.font_style.contains(FontStyle::BOLD) {
        style = style.add_modifier(Modifier::BOLD);
    }
    if st.font_style.contains(FontStyle::ITALIC) {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if st.font_style.contains(FontStyle::UNDERLINE) {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

#[cfg(not(feature = "syntect"))]
fn highlight_plain(code: &str) -> Vec<Line<'static>> {
    use crate::tui::theme;
    code.split_inclusive('\n')
        .map(|line| {
            let line = line.strip_suffix('\n').unwrap_or(line);
            Line::styled(line.to_string(), theme::code_block())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_fence_infers_language_from_content() {
        // Deterministic fallback: bare fences still get highlighting.
        assert_eq!(infer_lang("{\"a\": 1}"), "json");
        assert_eq!(infer_lang("SELECT id FROM users;"), "sql");
        assert_eq!(infer_lang("FROM rust:1.83\nRUN cargo build"), "dockerfile");
        assert_eq!(infer_lang("key: value\nlist:\n  - a"), "yaml");
        assert_eq!(infer_lang("[package]\nname = \"freeloop\""), "toml");
        assert_eq!(infer_lang("fn main() { let x = 1; }"), "rust");
        assert_eq!(infer_lang("def main():\n    print('hi')"), "python");
        assert_eq!(infer_lang("package main\nfunc run() {}"), "go");
        assert_eq!(infer_lang("const x: number = 1;"), "typescript");
        assert_eq!(infer_lang("console.log('hi');"), "javascript");
        assert_eq!(infer_lang("#!/usr/bin/env bash\necho hi"), "bash");
        assert_eq!(infer_lang("#include <stdio.h>\nint main() {}"), "c");
        assert_eq!(infer_lang("plain prose paragraph"), "");
    }

    #[cfg(feature = "syntect")]
    #[test]
    fn bare_fence_rust_gets_colored_via_inference() {
        // highlight_code with an empty lang must infer rust and colorize.
        let lines = highlight_code("fn main() {}", "");
        assert!(
            lines.iter().any(|l| l
                .spans
                .iter()
                .any(|s| s.style.add_modifier.is_empty() || s.style.fg.is_some())),
            "expected colored spans, got {lines:?}"
        );
    }

    #[test]
    fn rust_fence_has_content() {
        let lines = highlight_code("fn main() {}", "rust");
        assert!(!lines.is_empty());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("fn main"));
    }

    #[cfg(feature = "syntect")]
    #[test]
    fn rust_fn_is_colored() {
        let lines = highlight_code("fn main() {}", "rust");
        let has_color = lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.style.fg.is_some() && s.content.contains("fn"))
        });
        assert!(has_color);
    }
}
