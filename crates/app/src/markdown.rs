//! Markdown preview: CommonMark (+ GitHub tables, task lists,
//! strikethrough, footnotes) rendered to HTML for the side web view.
//!
//! Fenced code is highlighted with the editor's own tree-sitter grammars
//! and theme colours, local images are inlined as `data:` URIs (the page
//! is loaded from a string, so relative paths would not resolve), and
//! updates swap the body in place so the reader keeps their scroll position.

use std::path::Path;

use base64::Engine;
use pulldown_cmark::{html, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::syntax::{Lang, SyntaxHighlighter, HIGHLIGHT_NAMES};
use crate::theme::Theme;

fn css_color(c: [f32; 4]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if c[3] >= 0.999 {
        format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
    } else {
        format!("rgba({},{},{},{:.3})", b(c[0]), b(c[1]), b(c[2]), c[3])
    }
}

fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '&' => o.push_str("&amp;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

/// `<span class="hN">` runs for one code block.
fn highlight_code(hl: &mut SyntaxHighlighter, lang: Option<Lang>, code: &str) -> String {
    let Some(lang) = lang else { return escape(code) };
    let lines = hl.highlight_lines(lang, code);
    if lines.is_empty() {
        return escape(code);
    }
    let mut out = String::with_capacity(code.len() * 2);
    for (i, line) in code.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let chars: Vec<char> = line.chars().collect();
        let spans = lines.get(i).map(Vec::as_slice).unwrap_or(&[]);
        let mut col = 0usize;
        for sp in spans {
            let (s, e) = ((sp.start as usize).min(chars.len()), (sp.end as usize).min(chars.len()));
            if s < col || s >= e {
                continue;
            }
            out.push_str(&escape(&chars[col..s].iter().collect::<String>()));
            out.push_str(&format!("<span class=\"h{}\">{}</span>", sp.kind, escape(&chars[s..e].iter().collect::<String>())));
            col = e;
        }
        out.push_str(&escape(&chars[col.min(chars.len())..].iter().collect::<String>()));
    }
    out
}

fn mime_for(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

/// A local image as a `data:` URI (`None`: remote, missing or too big).
fn inline_image(url: &str, base: &Path) -> Option<String> {
    if url.contains("://") || url.starts_with("data:") || url.starts_with('#') {
        return None;
    }
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    let decoded = clean.replace("%20", " ");
    let path = if Path::new(&decoded).is_absolute() { Path::new(&decoded).to_path_buf() } else { base.join(&decoded) };
    let mime = mime_for(&path)?;
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > 8 << 20 {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// LaTeX as MathML (WebKit draws it; no script, no network). A formula
/// that does not convert shows its source, underlined in red, with the
/// error as a tooltip.
pub fn render_math(latex: &str, display: bool) -> String {
    let style = if display { latex2mathml::DisplayStyle::Block } else { latex2mathml::DisplayStyle::Inline };
    // A panic in the converter on odd input must not take the editor down.
    let converted = std::panic::catch_unwind(|| latex2mathml::latex_to_mathml(latex.trim(), style).map_err(|e| e.to_string())).unwrap_or_else(|_| Err("the formula could not be converted".into()));
    match converted {
        Ok(m) if display => format!("<div class=\"math-block\">{m}</div>"),
        Ok(m) => m,
        Err(e) => {
            let tag = if display { "div" } else { "span" };
            let src = if display { format!("$$ {} $$", latex.trim()) } else { format!("${latex}$") };
            format!("<{tag} class=\"math-error\" title=\"{}\">{}</{tag}>", escape(&e), escape(&src))
        }
    }
}

/// The HTML for the document body.
pub fn render_body(src: &str, base: &Path) -> String {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_MATH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut hl = SyntaxHighlighter::new();
    let mut events: Vec<Event> = Vec::new();
    let mut code: Option<(Option<Lang>, String, String)> = None;
    let mut in_meta = false;
    for ev in Parser::new_ext(src, opts) {
        match ev {
            Event::Start(Tag::MetadataBlock(_)) => in_meta = true,
            Event::End(TagEnd::MetadataBlock(_)) => in_meta = false,
            _ if in_meta => {}
            Event::Start(Tag::CodeBlock(kind)) => {
                let info = match &kind {
                    CodeBlockKind::Fenced(i) => i.split(|c: char| c.is_whitespace() || c == ',' || c == '{').next().unwrap_or("").to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                code = Some((crate::syntax::lang_for_name(&info), info, String::new()));
            }
            Event::Text(t) if code.is_some() => code.as_mut().unwrap().2.push_str(&t),
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, info, body)) = code.take() {
                    let body = body.strip_suffix('\n').unwrap_or(&body).to_string();
                    if info == "math" {
                        events.push(Event::Html(render_math(&body, true).into()));
                        continue;
                    }
                    let cls = if info.is_empty() { String::new() } else { format!(" data-lang=\"{}\"", escape(&info)) };
                    events.push(Event::Html(format!("<pre{cls}><code>{}</code></pre>\n", highlight_code(&mut hl, lang, &body)).into()));
                }
            }
            Event::InlineMath(t) => events.push(Event::InlineHtml(render_math(&t, false).into())),
            Event::DisplayMath(t) => events.push(Event::InlineHtml(render_math(&t, true).into())),
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
                let dest = inline_image(&dest_url, base).map(Into::into).unwrap_or(dest_url);
                events.push(Event::Start(Tag::Image { link_type, dest_url: dest, title, id }));
            }
            other => events.push(other),
        }
    }
    let mut out = String::with_capacity(src.len() * 2);
    html::push_html(&mut out, events.into_iter());
    out
}

/// Stylesheet in the editor theme's colours.
fn stylesheet(th: &Theme) -> String {
    let mut css = format!(
        r#"
:root {{ color-scheme: {scheme}; }}
html, body {{ margin: 0; background: {bg}; color: {fg}; }}
body {{ font: 15px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif; }}
#c {{ max-width: 860px; margin: 0 auto; padding: 24px 32px 64px; word-wrap: break-word; }}
h1, h2, h3, h4, h5, h6 {{ margin: 1.4em 0 .6em; font-weight: 600; line-height: 1.25; }}
h1 {{ font-size: 2em; padding-bottom: .3em; border-bottom: 1px solid {border}; }}
h2 {{ font-size: 1.5em; padding-bottom: .3em; border-bottom: 1px solid {border}; }}
h3 {{ font-size: 1.25em; }} h4 {{ font-size: 1em; }} h5 {{ font-size: .875em; }} h6 {{ font-size: .85em; color: {muted}; }}
#c > :first-child {{ margin-top: 0; }}
p, ul, ol, blockquote, table, pre {{ margin: 0 0 1em; }}
a {{ color: {accent}; text-decoration: none; }} a:hover {{ text-decoration: underline; }}
code {{ font: 13px/1.5 "SF Mono", Menlo, Consolas, monospace; background: {code_bg}; padding: .15em .4em; border-radius: 5px; }}
pre {{ background: {code_bg}; padding: 14px 16px; border-radius: 8px; overflow: auto; border: 1px solid {border}; }}
pre code {{ background: none; padding: 0; color: {code_fg}; }}
blockquote {{ margin-left: 0; padding: 0 1em; color: {muted}; border-left: 4px solid {border}; }}
hr {{ border: 0; border-top: 1px solid {border}; margin: 1.6em 0; }}
table {{ border-collapse: collapse; display: block; overflow: auto; }}
th, td {{ border: 1px solid {border}; padding: 6px 13px; }}
th {{ font-weight: 600; }} tr:nth-child(2n) {{ background: {stripe}; }}
img {{ max-width: 100%; }}
ul.contains-task-list, li:has(> input[type=checkbox]) {{ list-style: none; }}
li > input[type=checkbox] {{ margin: 0 .4em 0 -1.3em; }}
.footnote-definition {{ font-size: .9em; color: {muted}; }}
math {{ font-size: 1.1em; }}
.math-block {{ margin: 0 0 1em; overflow-x: auto; text-align: center; }}
.math-error {{ font: 13px/1.5 "SF Mono", Menlo, monospace; text-decoration: underline wavy {error}; text-underline-offset: 3px; cursor: help; }}
"#,
        error = css_color(th.error),
        scheme = if th.is_light { "light" } else { "dark" },
        bg = css_color(th.bg_editor),
        fg = css_color(th.fg_text),
        muted = css_color(th.fg_muted),
        border = css_color(th.border),
        accent = css_color(th.accent),
        code_bg = css_color(th.bg_code_block),
        code_fg = css_color(th.fg_code_block),
        stripe = if th.is_light { "rgba(0,0,0,.03)" } else { "rgba(255,255,255,.03)" },
    );
    for (i, _) in HIGHLIGHT_NAMES.iter().enumerate() {
        css.push_str(&format!(".h{i}{{color:{}}}", css_color(th.syntax[i])));
    }
    css
}

/// A whole page: styles, the body, and `__md(html)` for in-place updates.
pub fn render_page(src: &str, base: &Path, title: &str, th: &Theme) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'nonce-ide2md'; object-src 'none'; base-uri 'none'\">\
         <title>{}</title><style>{}</style>\
         <script nonce=\"ide2md\">window.__md=function(h){{var y=window.scrollY;document.getElementById('c').innerHTML=h;window.scrollTo(0,y);}};\
         window.__mdScroll=function(f){{var m=document.documentElement.scrollHeight-innerHeight;window.scrollTo(0,Math.max(0,m*f));}};</script>\
         </head><body><article id=\"c\">{}</article></body></html>",
        escape(title),
        stylesheet(th),
        render_body(src, base)
    )
}

/// JavaScript that replaces the shown body with `body`.
pub fn update_script(body: &str) -> String {
    format!("window.__md&&window.__md({})", serde_json::to_string(body).unwrap_or_else(|_| "\"\"".into()))
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx" | "mdown"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_gfm_and_highlights_code() {
        let src = "# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n\n~~gone~~\n\n```rust\nfn main() {}\n```\n";
        let html = render_body(src, Path::new("/"));
        assert!(html.contains("<h1>Title</h1>"), "{html}");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("type=\"checkbox\""), "{html}");
        assert!(html.contains("<del>gone</del>"), "{html}");
        assert!(html.contains("data-lang=\"rust\""), "{html}");
        assert!(html.contains("<span class=\"h10\">fn</span>"), "keyword highlighted: {html}");
    }

    #[test]
    fn math_renders_as_mathml_and_leaves_dollars_alone() {
        let src = "Euler: $e^{i\\pi} + 1 = 0$.\n\n$$\\frac{a}{b}$$\n\n```math\n\\sqrt{x^2}\n```\n\nPrices: $5 and $10.\n\nCode: `$x$`. Escaped: \\$y\\$.\n\nBad: $\\frac{1}$ and $\\left( x$\n\n- [ ] task\n\nNote[^1].\n\n[^1]: The footnote.\n";
        let html = render_body(src, Path::new("/"));
        // Inline, display and ```math formulas are MathML.
        assert!(html.contains("<math") && html.contains("<mi>e</mi>"), "{html}");
        assert!(html.contains("class=\"math-block\"") && html.contains("<mfrac>"), "{html}");
        assert!(html.contains("<msqrt>"), "{html}");
        // Prices, code spans and escaped dollars stay text.
        assert!(html.contains("Prices: $5 and $10."), "{html}");
        assert!(html.contains("<code>$x$</code>"), "{html}");
        assert!(html.contains("Escaped: $y$."), "{html}");
        // A formula that does not convert: its source, marked, with the error.
        assert!(html.contains("class=\"math-error\" title=\""), "{html}");
        // Task lists and footnotes.
        assert!(html.contains("type=\"checkbox\""), "{html}");
        assert!(html.contains("footnote-definition"), "{html}");
    }

    #[test]
    fn front_matter_is_hidden_and_local_images_inlined() {
        let d = std::env::temp_dir().join(format!("ide2-md-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("x.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let html = render_body("---\ntitle: t\n---\n\n![pic](x.png)\n", &d);
        assert!(!html.contains("title: t"), "{html}");
        assert!(html.contains("src=\"data:image/png;base64,"), "{html}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
