//! Markdown → the original client's own rich-label markup.
//!
//! The native mail body is not a plain Text: `xgame/panel/lobby/mail_panel.nxs`
//! `Panel.loaded` calls `_content.enable_rich_mode(...)` on
//! `PanelMailFrame/PanelMail/TextInfo`, and `_cur_mail_id_changed` assigns the
//! `js_dat.content` string with `_content.set_string(content)`. The bulletin
//! panel (`xgame/panel/activities/bulletin_message_panel.nxs`) and the notice
//! panel (`xgame/panel/activities/announce_panel.nxs`) do the same through
//! `set_richtext` / `enable_rich_mode`, so one converter serves all three.
//!
//! Markup is *not* guessed: every token below is produced by the original
//! scripts or parsed back by them.
//!
//! * `#r` — line break. `xgame/panel/shop/prop_gift_tips_panel.nxs`
//!   `Panel.set_content` embeds `'%s%%…%s  #r'` inside a TextInfo string and
//!   `common/chat/chat_mgr.nxs` `send_chat` strips `#r` before chat submit.
//! * `#cRRGGBB` … `#n` — colour run. `ui/widget/widget_text.nxs`
//!   `WidgetText.enable_rich_mode` builds `'#c%02x%02x%02x'`;
//!   `ui/ui_utils.nxs` / `common/message/message.nxs` `gen_bright_rich_msg`
//!   emit `'#c%06x%s#n'`; `utils/moments_utils.nxs` embeds
//!   `'#c804aef#%s##n'`; `const/const_res.nxs` stores `'#c3effff…'` literals.
//!   `#n` is the closing tag of that same format string.
//! * `#p(path)` — inline image from a client resource. `const/const_res.nxs`
//!   holds `'… #p(ui/resources/icon/icon_shop_coating_coating.png)%d, …'`,
//!   `utils/gacha_utils.nxs` builds `'#p(%s)%s'`, and
//!   `ui/widget/widget_text.nxs` `WidgetText.set_string` rewrites emotes into
//!   `'#p(ui/resource/icon/%s.png)'` while rich mode is on.
//! * `#E(click_id)` … `#e` — clickable run. `xgame/panel/lobby/lobby_invite_panel.nxs`
//!   stores `'…#E(recruit_%d_%d_%d)#cb1f01e[点击加入]#n#e'`,
//!   `common/login_panel.nxs` stores `'… #B#E(outurl_https://beian.miit.gov.cn/)#cE6F7FF… #e#n'`.
//!   `common/chat/richtext_link.nxs` `get_click_id` parses the id with the
//!   regex `#E\(.*\)`, and `parse_click_richtext_info` splits it on `_` into a
//!   handler key plus argument — `url`/`outurl` open a web view. The mail panel
//!   wires exactly that parser: `_on_content_click` →
//!   `richtext_link.parse_click_richtext_info`.
//!
//! Anything else Markdown offers (bold, italic, headings, tables, HTML) has no
//! verified native tag, so it degrades to plain text. Nothing in this module
//! emits HTML and nothing in it can produce a tag the client cannot render.

use std::fmt;

/// Native line break tag.
pub const RICH_NEWLINE: &str = "#r";
/// Native colour run opener prefix; six lowercase/uppercase hex digits follow.
pub const RICH_COLOR_PREFIX: &str = "#c";
/// Native colour run closer.
pub const RICH_COLOR_CLOSE: &str = "#n";
/// Native inline image opener prefix.
pub const RICH_IMAGE_PREFIX: &str = "#p(";
/// Native clickable run opener prefix.
pub const RICH_CLICK_PREFIX: &str = "#E(";
/// Native clickable run closer.
pub const RICH_CLICK_CLOSE: &str = "#e";
/// In-pack icon namespace accepted by `#p(...)`.
pub const RICH_ICON_PREFIX: &str = "ui/resources/icon/";

/// Hard ceiling for one mail body. The native label is fixed-size UI; long
/// bodies only scroll badly and cost bandwidth on every login.
pub const MAX_MAIL_CHARS: usize = 4000;
/// The bulletin is a single scrolling line.
pub const MAX_MARQUEE_CHARS: usize = 180;

/// Link prefixes honoured by `common/chat/richtext_link.nxs`
/// (`url`, `outurl` both call the engine web view).
const RICH_LINK_KEY: &str = "outurl";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichOptions {
    pub allow_images: bool,
    pub single_line: bool,
    pub max_chars: usize,
}

impl RichOptions {
    /// Mail body, notice panel: multi-line rich label with in-pack icons.
    pub const fn mail() -> Self {
        Self {
            allow_images: true,
            single_line: false,
            max_chars: MAX_MAIL_CHARS,
        }
    }

    /// Lobby bulletin / marquee: one line, text only.
    pub const fn marquee() -> Self {
        Self {
            allow_images: false,
            single_line: true,
            max_chars: MAX_MARQUEE_CHARS,
        }
    }
}

impl Default for RichOptions {
    fn default() -> Self {
        Self::mail()
    }
}

/// Converted body plus everything that had to be degraded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichRender {
    /// Native rich-label markup handed to `js_dat.content`.
    pub markup: String,
    /// Same text with the native tags removed, for logs and admin previews.
    pub plain: String,
    /// Human-readable degradations, already deduplicated.
    pub notes: Vec<String>,
}

impl fmt::Display for RichRender {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.markup)
    }
}

#[derive(Default)]
struct Notes {
    items: Vec<String>,
}

impl Notes {
    fn push(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.items.iter().any(|existing| existing == &note) {
            self.items.push(note);
        }
    }
}

/// Convert Markdown into the native rich-label markup.
pub fn markdown_to_rich(markdown: &str, options: RichOptions) -> RichRender {
    let mut notes = Notes::default();
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    for raw in normalized.split('\n') {
        let line = raw.trim_end();
        let lead = line.trim_start();
        if lead.starts_with("```") || lead.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            lines.push(format!("  {}", render_literal(line, options, &mut notes)));
            continue;
        }
        if lead.is_empty() {
            lines.push(String::new());
            continue;
        }
        if is_horizontal_rule(lead) {
            lines.push("————".to_string());
            continue;
        }
        if is_table_rule(lead) {
            continue;
        }
        let (indent, body) = split_indent(line);
        let body = strip_heading(body);
        if body.starts_with('>') {
            let quote = body.trim_start_matches('>').trim_start();
            let rendered = render_inline(quote, options, &mut notes);
            lines.push(format!("{indent}> {rendered}"));
            continue;
        }
        if let Some((marker, rest)) = split_list_marker(body) {
            let rendered = render_inline(rest, options, &mut notes);
            lines.push(format!("{indent}{marker} {rendered}"));
            continue;
        }
        if is_table_row(lead) {
            let cells = table_cells(lead);
            let rendered: Vec<String> = cells
                .iter()
                .map(|cell| render_inline(cell, options, &mut notes))
                .collect();
            lines.push(format!("{indent}{}", rendered.join("  ")));
            continue;
        }
        let rendered = render_inline(body, options, &mut notes);
        lines.push(format!("{indent}{rendered}"));
    }

    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    let separator = if options.single_line {
        " "
    } else {
        RICH_NEWLINE
    };
    let mut markup = lines.join(separator);
    if markup.chars().count() > options.max_chars {
        let kept: String = markup.chars().take(options.max_chars).collect();
        markup = kept + "…";
        notes.push(format!("正文超过 {} 字，已截断。", options.max_chars));
    }
    let plain = strip_rich_markup(&markup, options.single_line);
    RichRender {
        markup,
        plain,
        notes: notes.items,
    }
}

/// Mail body conversion with the mail defaults.
pub fn markdown_to_mail_body(markdown: &str) -> RichRender {
    markdown_to_rich(markdown, RichOptions::mail())
}

/// Lobby bulletin conversion with the marquee defaults.
pub fn markdown_to_marquee(markdown: &str) -> RichRender {
    markdown_to_rich(markdown, RichOptions::marquee())
}

/// Remove the native tags so the same text can be logged or previewed.
pub fn strip_rich_markup(markup: &str, single_line: bool) -> String {
    let chars: Vec<char> = markup.chars().collect();
    let mut out = String::with_capacity(markup.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '#' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        match chars.get(index + 1) {
            Some('r') => {
                out.push(if single_line { ' ' } else { '\n' });
                index += 2;
            }
            Some('n') | Some('e') => index += 2,
            Some('c') => {
                let mut cursor = index + 2;
                let mut digits = 0;
                while digits < 6 && chars.get(cursor).is_some_and(|ch| ch.is_ascii_hexdigit()) {
                    cursor += 1;
                    digits += 1;
                }
                index = if digits == 6 { cursor } else { index + 1 };
            }
            Some('p') if chars.get(index + 2) == Some(&'(') => {
                let end = find_close(&chars, index + 2);
                out.push_str("[图片]");
                index = end.map_or(index + 1, |pos| pos + 1);
            }
            Some('E') if chars.get(index + 2) == Some(&'(') => {
                let end = find_close(&chars, index + 2);
                index = end.map_or(index + 1, |pos| pos + 1);
            }
            _ => {
                out.push('#');
                index += 1;
            }
        }
    }
    out
}

fn find_close(chars: &[char], open: usize) -> Option<usize> {
    let mut index = open + 1;
    while index < chars.len() {
        if chars[index] == ')' {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
    trimmed.len() >= 3
        && (trimmed.chars().all(|ch| ch == '-')
            || trimmed.chars().all(|ch| ch == '*')
            || trimmed.chars().all(|ch| ch == '_'))
}

fn is_table_rule(line: &str) -> bool {
    line.contains('|')
        && line.contains('-')
        && line
            .chars()
            .all(|ch| matches!(ch, '|' | '-' | ':' | ' ' | '\t'))
}

fn is_table_row(line: &str) -> bool {
    line.starts_with('|') && line.ends_with('|') && line.matches('|').count() >= 2
}

fn table_cells(line: &str) -> Vec<String> {
    line.trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn split_indent(line: &str) -> (&str, &str) {
    let trimmed = line.trim_start_matches(' ');
    let width = (line.len() - trimmed.len()).min(8);
    (&line[..width], trimmed)
}

fn strip_heading(body: &str) -> &str {
    let hashes = body.chars().take_while(|ch| *ch == '#').count();
    if (1..=6).contains(&hashes) {
        if let Some(rest) = body[hashes..].strip_prefix(' ') {
            return rest.trim_start();
        }
    }
    body
}

fn split_list_marker(body: &str) -> Option<(String, &str)> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = body.strip_prefix(marker) {
            return Some(("•".to_string(), rest.trim_start()));
        }
    }
    let digits = body.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits > 0 && digits <= 3 {
        let rest = &body[digits..];
        if let Some(rest) = rest.strip_prefix(". ") {
            return Some((format!("{}.", &body[..digits]), rest.trim_start()));
        }
        if let Some(rest) = rest.strip_prefix(") ") {
            return Some((format!("{}.", &body[..digits]), rest.trim_start()));
        }
    }
    None
}

/// Text that must never be interpreted: fenced code blocks.
fn render_literal(line: &str, _options: RichOptions, _notes: &mut Notes) -> String {
    escape_plain(line)
}

fn render_inline(text: &str, options: RichOptions, notes: &mut Notes) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 16);
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            '\\' if index + 1 < chars.len() => {
                push_text_char(&mut out, chars[index + 1]);
                index += 2;
            }
            '!' if chars.get(index + 1) == Some(&'[') => {
                if let Some((alt, target, next)) = parse_bracket(&chars, index + 1) {
                    out.push_str(&render_image(&alt, &target, options, notes));
                    index = next;
                } else {
                    push_text_char(&mut out, ch);
                    index += 1;
                }
            }
            '[' => {
                if let Some((label, target, next)) = parse_bracket(&chars, index) {
                    out.push_str(&render_link(&label, &target, notes));
                    index = next;
                } else {
                    push_text_char(&mut out, ch);
                    index += 1;
                }
            }
            '*' if chars.get(index + 1) == Some(&'*') => {
                notes.push("粗体没有原生富文本标签，已保留文字。");
                index += 2;
            }
            '_' if chars.get(index + 1) == Some(&'_') => {
                notes.push("粗体没有原生富文本标签，已保留文字。");
                index += 2;
            }
            '*' => {
                if is_emphasis_marker(&chars, index) {
                    notes.push("斜体没有原生富文本标签，已保留文字。");
                } else {
                    push_text_char(&mut out, ch);
                }
                index += 1;
            }
            '`' => {
                notes.push("行内代码没有原生富文本标签，已保留文字。");
                index += 1;
                while index < chars.len() && chars[index] != '`' {
                    push_text_char(&mut out, chars[index]);
                    index += 1;
                }
                if index < chars.len() {
                    index += 1;
                }
            }
            '<' => {
                if let Some(end) = chars[index..].iter().position(|item| *item == '>') {
                    let inner: String = chars[index + 1..index + end].iter().collect();
                    let trimmed = inner.trim();
                    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                        out.push_str(&render_link(trimmed, trimmed, notes));
                    } else {
                        notes.push("HTML 标签已移除。");
                    }
                    index += end + 1;
                } else {
                    push_text_char(&mut out, ch);
                    index += 1;
                }
            }
            '#' => {
                if starts_native_tag(&chars[index..]) {
                    notes.push("正文里的富文本标签字符已转义。");
                    out.push('＃');
                } else {
                    out.push('#');
                }
                index += 1;
            }
            _ => {
                push_text_char(&mut out, ch);
                index += 1;
            }
        }
    }
    out
}

fn is_emphasis_marker(chars: &[char], index: usize) -> bool {
    let before_ok = index == 0 || chars[index - 1].is_whitespace();
    let after = chars.get(index + 1).copied().unwrap_or(' ');
    before_ok && !after.is_whitespace()
}

fn push_text_char(out: &mut String, ch: char) {
    match ch {
        '<' => out.push('＜'),
        '>' => out.push('＞'),
        _ => out.push(ch),
    }
}

/// `[label](target)` starting at `open` (`[`). Returns label, target, next index.
fn parse_bracket(chars: &[char], open: usize) -> Option<(String, String, usize)> {
    let mut close = open + 1;
    while close < chars.len() && chars[close] != ']' {
        close += 1;
    }
    if close + 1 >= chars.len() || chars[close] != ']' || chars[close + 1] != '(' {
        return None;
    }
    let mut paren = close + 2;
    while paren < chars.len() && chars[paren] != ')' {
        paren += 1;
    }
    if paren >= chars.len() {
        return None;
    }
    let label: String = chars[open + 1..close].iter().collect();
    let target: String = chars[close + 2..paren].iter().collect();
    Some((label, target, paren + 1))
}

fn render_link(label: &str, target: &str, notes: &mut Notes) -> String {
    let label = strip_emphasis(label);
    let label = escape_plain(&label);
    match safe_click_target(target) {
        Some(url) => format!("{RICH_CLICK_PREFIX}{RICH_LINK_KEY}_{url}){label}{RICH_CLICK_CLOSE}"),
        None => {
            notes.push(format!(
                "链接目标不是 http/https 地址，已降级为文字：{}",
                escape_plain(target.trim())
            ));
            format!("{label}（{}）", escape_plain(target.trim()))
        }
    }
}

fn render_image(alt: &str, target: &str, options: RichOptions, notes: &mut Notes) -> String {
    let alt = escape_plain(&strip_emphasis(alt));
    let source = target.trim().trim_matches(|ch| ch == '<' || ch == '>');
    if !options.allow_images {
        notes.push("跑马灯不支持图片，已降级为文字。".to_string());
        return fallback_image(&alt, source);
    }
    match icon_name(source) {
        Some(name) => format!("{RICH_IMAGE_PREFIX}{RICH_ICON_PREFIX}{name}.png)"),
        None => {
            notes.push(
                "图片只支持客户端包内资源 ui/resources/icon/<名字>.png，其余已降级为文字。"
                    .to_string(),
            );
            fallback_image(&alt, source)
        }
    }
}

fn fallback_image(alt: &str, source: &str) -> String {
    if alt.is_empty() {
        format!("[图片：{}]", escape_plain(source))
    } else {
        format!("[图片：{alt}]")
    }
}

/// Accept only `ui/resources/icon/<name>.png` (or the singular `resource`
/// spelling the widget rewrite itself uses) with a plain icon stem.
fn icon_name(source: &str) -> Option<&str> {
    let rest = source
        .strip_prefix(RICH_ICON_PREFIX)
        .or_else(|| source.strip_prefix("ui/resource/icon/"))?;
    let name = rest.strip_suffix(".png")?;
    if name.is_empty() || name.len() > 64 {
        return None;
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
    {
        return None;
    }
    Some(name)
}

/// HTTP(S) only, percent-encoded so the id survives the `_` split inside
/// `richtext_link.parse_click_richtext_info` and the `#E(...)` regex.
fn safe_click_target(target: &str) -> Option<String> {
    let target = target.trim().trim_matches(|ch| ch == '<' || ch == '>');
    let lower = target.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    if target.len() > 512 {
        return None;
    }
    let mut encoded = String::with_capacity(target.len() + 8);
    for byte in target.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'~'
                    | b':'
                    | b'/'
                    | b'?'
                    | b'['
                    | b']'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b'%'
            );
        if keep {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(encoded)
}

fn strip_emphasis(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' | '`' => {}
            '_' if chars.peek() == Some(&'_') => {
                chars.next();
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Escape a text run so user content can never start a native tag.
fn escape_plain(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '#' && starts_native_tag(&chars[index..]) {
            out.push('＃');
            index += 1;
            continue;
        }
        push_text_char(&mut out, chars[index]);
        index += 1;
    }
    out
}

fn starts_native_tag(rest: &[char]) -> bool {
    match rest.get(1) {
        Some('c') => rest.get(2).is_some_and(|ch| ch.is_ascii_hexdigit()),
        Some('n') | Some('e') | Some('r') | Some('B') => true,
        Some('E') | Some('p') => rest.get(2) == Some(&'('),
        _ => false,
    }
}


