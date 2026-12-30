#![no_std]

extern crate alloc;

use alloc::vec::Vec;

/// A parsed HTML attribute. Names and values borrow from the original source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute<'a> {
    pub name: &'a str,
    pub value: &'a str,
}

/// A lightweight token emitted by the first-stage HTML tokenizer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HtmlToken<'a> {
    Text(&'a str),
    Comment(&'a str),
    Doctype(&'a str),
    StartTag {
        name: &'a str,
        attributes: Vec<Attribute<'a>>,
        self_closing: bool,
    },
    EndTag {
        name: &'a str,
    },
}

/// Tokenizes a useful HTML subset without allocating copies of source strings.
///
/// This is the first browser milestone, not a complete WHATWG-compliant HTML parser.
pub fn tokenize(source: &str) -> Vec<HtmlToken<'_>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        if bytes[cursor] != b'<' {
            let start = cursor;
            while cursor < bytes.len() && bytes[cursor] != b'<' {
                cursor += 1;
            }
            if start < cursor {
                tokens.push(HtmlToken::Text(&source[start..cursor]));
            }
            continue;
        }

        if source[cursor..].starts_with("<!--") {
            let content_start = cursor + 4;
            if let Some(relative_end) = source[content_start..].find("-->") {
                let content_end = content_start + relative_end;
                tokens.push(HtmlToken::Comment(&source[content_start..content_end]));
                cursor = content_end + 3;
            } else {
                tokens.push(HtmlToken::Comment(&source[content_start..]));
                break;
            }
            continue;
        }

        if source[cursor..]
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<!doctype"))
        {
            let content_start = cursor + 2;
            if let Some(relative_end) = source[content_start..].find('>') {
                let content_end = content_start + relative_end;
                tokens.push(HtmlToken::Doctype(&source[content_start..content_end]));
                cursor = content_end + 1;
            } else {
                tokens.push(HtmlToken::Doctype(&source[content_start..]));
                break;
            }
            continue;
        }

        if source[cursor..].starts_with("</") {
            let mut position = cursor + 2;
            skip_whitespace(bytes, &mut position);
            let name_start = position;
            while position < bytes.len() && is_name_byte(bytes[position]) {
                position += 1;
            }

            if name_start == position {
                tokens.push(HtmlToken::Text(&source[cursor..cursor + 1]));
                cursor += 1;
                continue;
            }

            let name = &source[name_start..position];
            if let Some(relative_end) = source[position..].find('>') {
                tokens.push(HtmlToken::EndTag { name });
                cursor = position + relative_end + 1;
            } else {
                tokens.push(HtmlToken::EndTag { name });
                break;
            }
            continue;
        }

        let mut position = cursor + 1;
        let name_start = position;
        while position < bytes.len() && is_name_byte(bytes[position]) {
            position += 1;
        }

        if name_start == position {
            tokens.push(HtmlToken::Text(&source[cursor..cursor + 1]));
            cursor += 1;
            continue;
        }

        let name = &source[name_start..position];
        let mut attributes = Vec::new();
        let mut self_closing = false;

        loop {
            skip_whitespace(bytes, &mut position);

            if position >= bytes.len() {
                cursor = bytes.len();
                break;
            }

            if bytes[position] == b'>' {
                position += 1;
                cursor = position;
                break;
            }

            if bytes[position] == b'/'
                && bytes.get(position + 1).copied() == Some(b'>')
            {
                self_closing = true;
                position += 2;
                cursor = position;
                break;
            }

            let attribute_start = position;
            while position < bytes.len()
                && !bytes[position].is_ascii_whitespace()
                && bytes[position] != b'='
                && bytes[position] != b'>'
                && bytes[position] != b'/'
            {
                position += 1;
            }

            if attribute_start == position {
                position += 1;
                continue;
            }

            let attribute_name = &source[attribute_start..position];
            skip_whitespace(bytes, &mut position);

            let value = if position < bytes.len() && bytes[position] == b'=' {
                position += 1;
                skip_whitespace(bytes, &mut position);
                parse_attribute_value(source, bytes, &mut position)
            } else {
                &source[position..position]
            };

            attributes.push(Attribute {
                name: attribute_name,
                value,
            });
        }

        self_closing |= is_void_element(name);
        tokens.push(HtmlToken::StartTag {
            name,
            attributes,
            self_closing,
        });
    }

    tokens
}

fn skip_whitespace(bytes: &[u8], position: &mut usize) {
    while *position < bytes.len() && bytes[*position].is_ascii_whitespace() {
        *position += 1;
    }
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.')
}

fn parse_attribute_value<'a>(
    source: &'a str,
    bytes: &[u8],
    position: &mut usize,
) -> &'a str {
    if *position >= bytes.len() {
        return &source[bytes.len()..];
    }

    let quote = bytes[*position];
    if quote == b'"' || quote == b'\'' {
        *position += 1;
        let start = *position;

        while *position < bytes.len() && bytes[*position] != quote {
            *position += 1;
        }

        let end = *position;
        if *position < bytes.len() {
            *position += 1;
        }
        return &source[start..end];
    }

    let start = *position;
    while *position < bytes.len()
        && !bytes[*position].is_ascii_whitespace()
        && bytes[*position] != b'>'
        && !(bytes[*position] == b'/' && bytes.get(*position + 1) == Some(&b'>'))
    {
        *position += 1;
    }

    &source[start..*position]
}

fn is_void_element(name: &str) -> bool {
    [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta",
        "param", "source", "track", "wbr",
    ]
    .iter()
    .any(|element| name.eq_ignore_ascii_case(element))
}

#[cfg(test)]
mod tests {
    use super::{tokenize, Attribute, HtmlToken};

    #[test]
    fn tokenizes_tags_text_and_attributes() {
        let tokens = tokenize(r#"<p class="lead">Hello</p>"#);

        assert_eq!(
            tokens,
            alloc::vec![
                HtmlToken::StartTag {
                    name: "p",
                    attributes: alloc::vec![Attribute {
                        name: "class",
                        value: "lead"
                    }],
                    self_closing: false
                },
                HtmlToken::Text("Hello"),
                HtmlToken::EndTag { name: "p" }
            ]
        );
    }

    #[test]
    fn tokenizes_comments_and_doctype() {
        let tokens = tokenize("<!doctype html><!-- note --><br>");

        assert_eq!(
            tokens,
            alloc::vec![
                HtmlToken::Doctype("doctype html"),
                HtmlToken::Comment(" note "),
                HtmlToken::StartTag {
                    name: "br",
                    attributes: alloc::vec![],
                    self_closing: true
                }
            ]
        );
    }

    #[test]
    fn handles_utf8_text_without_copying_or_splitting_characters() {
        let tokens = tokenize("<title>Привет, мир</title>");

        assert_eq!(tokens[1], HtmlToken::Text("Привет, мир"));
    }

    #[test]
    fn parses_unquoted_and_boolean_attributes() {
        let tokens = tokenize("<input disabled type=text>");

        assert_eq!(
            tokens[0],
            HtmlToken::StartTag {
                name: "input",
                attributes: alloc::vec![
                    Attribute {
                        name: "disabled",
                        value: ""
                    },
                    Attribute {
                        name: "type",
                        value: "text"
                    }
                ],
                self_closing: true
            }
        );
    }
}


/// A node in the lightweight HTML document tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomNode<'a> {
    Element(Element<'a>),
    Text(&'a str),
    Comment(&'a str),
}

/// An HTML element with borrowed source names and attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element<'a> {
    pub name: &'a str,
    pub attributes: Vec<Attribute<'a>>,
    pub children: Vec<DomNode<'a>>,
}

impl<'a> Element<'a> {
    pub fn attribute(&self, name: &str) -> Option<&'a str> {
        self.attributes
            .iter()
            .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
            .map(|attribute| attribute.value)
    }

    pub fn text_content(&self) -> alloc::string::String {
        let mut output = alloc::string::String::new();
        append_text(&self.children, &mut output);
        output
    }
}

/// A parsed HTML document. This intentionally supports a small, safe subset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HtmlDocument<'a> {
    pub children: Vec<DomNode<'a>>,
}

impl<'a> HtmlDocument<'a> {
    pub fn parse(source: &'a str) -> Self {
        let tokens = tokenize(source);
        let mut document = Self::default();
        let mut open_elements: Vec<Element<'a>> = Vec::new();

        for token in tokens {
            match token {
                HtmlToken::Text(text) => {
                    if !text.is_empty() {
                        append_node(
                            &mut document.children,
                            &mut open_elements,
                            DomNode::Text(text),
                        );
                    }
                }
                HtmlToken::Comment(text) => append_node(
                    &mut document.children,
                    &mut open_elements,
                    DomNode::Comment(text),
                ),
                HtmlToken::Doctype(_) => {}
                HtmlToken::StartTag {
                    name,
                    attributes,
                    self_closing,
                } => {
                    let element = Element {
                        name,
                        attributes,
                        children: Vec::new(),
                    };

                    if self_closing {
                        append_node(
                            &mut document.children,
                            &mut open_elements,
                            DomNode::Element(element),
                        );
                    } else {
                        open_elements.push(element);
                    }
                }
                HtmlToken::EndTag { name } => {
                    let Some(match_index) = open_elements
                        .iter()
                        .rposition(|element| element.name.eq_ignore_ascii_case(name))
                    else {
                        continue;
                    };

                    let mut descendants = Vec::new();
                    while open_elements.len() > match_index + 1 {
                        if let Some(descendant) = open_elements.pop() {
                            descendants.push(descendant);
                        }
                    }

                    let Some(mut matching_element) = open_elements.pop() else {
                        continue;
                    };

                    while let Some(descendant) = descendants.pop() {
                        matching_element
                            .children
                            .push(DomNode::Element(descendant));
                    }

                    append_node(
                        &mut document.children,
                        &mut open_elements,
                        DomNode::Element(matching_element),
                    );
                }
            }
        }

        // Close any remaining elements at end-of-file.
        while let Some(element) = open_elements.pop() {
            append_node(
                &mut document.children,
                &mut open_elements,
                DomNode::Element(element),
            );
        }

        document
    }

    pub fn text_content(&self) -> alloc::string::String {
        let mut output = alloc::string::String::new();
        append_text(&self.children, &mut output);
        output
    }

    pub fn first_element(&self, name: &str) -> Option<&Element<'a>> {
        find_element(&self.children, name)
    }
}

fn append_node<'a>(
    roots: &mut Vec<DomNode<'a>>,
    open_elements: &mut Vec<Element<'a>>,
    node: DomNode<'a>,
) {
    if let Some(parent) = open_elements.last_mut() {
        parent.children.push(node);
    } else {
        roots.push(node);
    }
}

fn append_text(nodes: &[DomNode<'_>], output: &mut alloc::string::String) {
    let mut pending: Vec<&DomNode<'_>> = nodes.iter().rev().collect();

    while let Some(node) = pending.pop() {
        match node {
            DomNode::Text(text) => output.push_str(text),
            DomNode::Element(element) => {
                for child in element.children.iter().rev() {
                    pending.push(child);
                }
            }
            DomNode::Comment(_) => {}
        }
    }
}

fn find_element<'nodes, 'source>(
    nodes: &'nodes [DomNode<'source>],
    wanted: &str,
) -> Option<&'nodes Element<'source>> {
    let mut pending: Vec<&'nodes DomNode<'source>> = nodes.iter().rev().collect();

    while let Some(node) = pending.pop() {
        if let DomNode::Element(element) = node {
            if element.name.eq_ignore_ascii_case(wanted) {
                return Some(element);
            }

            for child in element.children.iter().rev() {
                pending.push(child);
            }
        }
    }

    None
}

#[cfg(test)]
mod dom_tests {
    use super::{DomNode, HtmlDocument};

    #[test]
    fn builds_nested_document_tree() {
        let document = HtmlDocument::parse(
            "<main><h1>Title</h1><p>Hello <b>Rust</b></p></main>",
        );

        assert_eq!(document.text_content(), "TitleHello Rust");

        let main = document.first_element("main").unwrap();
        assert_eq!(main.children.len(), 2);

        let paragraph = main.children.iter().find_map(|node| match node {
            DomNode::Element(element) if element.name == "p" => Some(element),
            _ => None,
        }).unwrap();

        assert_eq!(paragraph.text_content(), "Hello Rust");
    }

    #[test]
    fn keeps_void_elements_as_children() {
        let document = HtmlDocument::parse("<div>A<br>B</div>");
        let div = document.first_element("div").unwrap();

        assert_eq!(div.children.len(), 3);
        assert!(matches!(
            &div.children[1],
            DomNode::Element(element) if element.name == "br"
        ));
    }

    #[test]
    fn finds_attributes_case_insensitively() {
        let document = HtmlDocument::parse(r#"<a HREF="/help">Help</a>"#);
        let link = document.first_element("a").unwrap();

        assert_eq!(link.attribute("href"), Some("/help"));
    }

    #[test]
    fn ignores_unmatched_end_tags() {
        let document = HtmlDocument::parse("</unknown><p>Safe</p>");
        assert_eq!(document.text_content(), "Safe");
    }
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub background: Option<Color>,
    pub font_size_px: u8,
    pub margin_px: u8,
    pub padding_px: u8,
    pub width_px: Option<u16>,
    pub height_px: Option<u16>,
    pub text_align: TextAlign,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            color: Color { red: 0, green: 0, blue: 0 },
            background: None,
            font_size_px: 16,
            margin_px: 0,
            padding_px: 0,
            width_px: None,
            height_px: None,
            text_align: TextAlign::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Declaration<'a> {
    name: &'a str,
    value: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CssRule<'a> {
    selectors: &'a str,
    declarations: Vec<Declaration<'a>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleSheet<'a> {
    rules: Vec<CssRule<'a>>,
}

impl<'a> StyleSheet<'a> {
    /// Parses a deliberately small CSS subset: simple selectors and declarations.
    pub fn parse(source: &'a str) -> Self {
        let mut sheet = Self::default();
        let mut rest = source;

        while let Some(open) = rest.find('{') {
            let selectors = rest[..open].trim();
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('}') else {
                break;
            };

            let declarations = parse_declarations(&after_open[..close]);
            if !selectors.is_empty() && !declarations.is_empty() {
                sheet.rules.push(CssRule {
                    selectors,
                    declarations,
                });
            }

            rest = &after_open[close + 1..];
        }

        sheet
    }

    pub fn style_for(&self, element: &Element<'_>) -> ComputedStyle {
        let mut style = default_style_for(element.name);

        for rule in &self.rules {
            if selector_list_matches(rule.selectors, element) {
                apply_declarations(&mut style, &rule.declarations);
            }
        }

        // Inline styles have higher priority than stylesheet rules.
        if let Some(inline) = element.attribute("style") {
            let declarations = parse_declarations(inline);
            apply_declarations(&mut style, &declarations);
        }

        style
    }
}

fn parse_declarations(source: &str) -> Vec<Declaration<'_>> {
    let mut result = Vec::new();

    for part in source.split(';') {
        let Some(separator) = part.find(':') else {
            continue;
        };

        let name = part[..separator].trim();
        let value = part[separator + 1..].trim();

        if !name.is_empty() && !value.is_empty() {
            result.push(Declaration {
                name,
                value: strip_important(value),
            });
        }
    }

    result
}

fn strip_important(value: &str) -> &str {
    value
        .strip_suffix("!important")
        .map(str::trim)
        .unwrap_or(value)
}

fn selector_list_matches(selectors: &str, element: &Element<'_>) -> bool {
    selectors
        .split(',')
        .map(str::trim)
        .any(|selector| simple_selector_matches(selector, element))
}

fn simple_selector_matches(selector: &str, element: &Element<'_>) -> bool {
    if selector == "*" {
        return true;
    }

    if let Some(id) = selector.strip_prefix('#') {
        return element.attribute("id") == Some(id);
    }

    if let Some(class) = selector.strip_prefix('.') {
        return element
            .attribute("class")
            .is_some_and(|classes| classes.split_ascii_whitespace().any(|item| item == class));
    }

    if let Some((tag, class)) = selector.split_once('.') {
        return element.name.eq_ignore_ascii_case(tag)
            && element
                .attribute("class")
                .is_some_and(|classes| classes.split_ascii_whitespace().any(|item| item == class));
    }

    element.name.eq_ignore_ascii_case(selector)
}

fn default_style_for(name: &str) -> ComputedStyle {
    let mut style = ComputedStyle::default();
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "address" | "article" | "blockquote" | "body" | "div" | "footer" | "form"
            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "hr"
            | "li" | "main" | "nav" | "ol" | "p" | "pre" | "section" | "ul"
    ) {
        style.display = Display::Block;
    }

    if name.eq_ignore_ascii_case("h1") {
        style.font_size_px = 32;
    } else if name.eq_ignore_ascii_case("h2") {
        style.font_size_px = 24;
    } else if name.eq_ignore_ascii_case("h3") {
        style.font_size_px = 20;
    }

    style
}

fn apply_declarations(style: &mut ComputedStyle, declarations: &[Declaration<'_>]) {
    for declaration in declarations {
        match declaration.name.to_ascii_lowercase().as_str() {
            "display" => {
                style.display = match declaration.value {
                    "block" => Display::Block,
                    "inline" => Display::Inline,
                    "none" => Display::None,
                    _ => style.display,
                };
            }
            "color" => {
                if let Some(color) = parse_color(declaration.value) {
                    style.color = color;
                }
            }
            "background" | "background-color" => {
                style.background = parse_color(declaration.value);
            }
            "font-size" => {
                if let Some(value) = parse_px(declaration.value) {
                    style.font_size_px = value.clamp(6, 48) as u8;
                }
            }
            "margin" => {
                if let Some(value) = parse_px(declaration.value) {
                    style.margin_px = value.min(64) as u8;
                }
            }
            "padding" => {
                if let Some(value) = parse_px(declaration.value) {
                    style.padding_px = value.min(64) as u8;
                }
            }
            "width" => style.width_px = parse_px(declaration.value),
            "height" => style.height_px = parse_px(declaration.value),
            "text-align" => {
                style.text_align = match declaration.value {
                    "left" => TextAlign::Left,
                    "center" => TextAlign::Center,
                    "right" => TextAlign::Right,
                    _ => style.text_align,
                };
            }
            _ => {}
        }
    }
}

fn parse_px(value: &str) -> Option<u16> {
    let value = value.strip_suffix("px")?.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn parse_color(value: &str) -> Option<Color> {
    if value.eq_ignore_ascii_case("black") {
        return Some(Color { red: 0, green: 0, blue: 0 });
    }
    if value.eq_ignore_ascii_case("white") {
        return Some(Color { red: 255, green: 255, blue: 255 });
    }
    if value.eq_ignore_ascii_case("red") {
        return Some(Color { red: 255, green: 0, blue: 0 });
    }
    if value.eq_ignore_ascii_case("green") {
        return Some(Color { red: 0, green: 128, blue: 0 });
    }
    if value.eq_ignore_ascii_case("blue") {
        return Some(Color { red: 0, green: 0, blue: 255 });
    }
    if value.eq_ignore_ascii_case("gray") || value.eq_ignore_ascii_case("grey") {
        return Some(Color { red: 128, green: 128, blue: 128 });
    }

    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }

    let red = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let green = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let blue = u8::from_str_radix(&hex[4..6], 16).ok()?;

    Some(Color { red, green, blue })
}

#[cfg(test)]
mod css_tests {
    use super::{Color, Display, HtmlDocument, StyleSheet, TextAlign};

    #[test]
    fn applies_tag_class_and_id_rules() {
        let document = HtmlDocument::parse(
            r#"<p id="intro" class="lead big">Hello</p>"#,
        );
        let element = document.first_element("p").unwrap();
        let sheet = StyleSheet::parse(
            "p { display: block; } .lead { color: #123456; } #intro { font-size: 20px; }",
        );

        let style = sheet.style_for(element);

        assert_eq!(style.display, Display::Block);
        assert_eq!(style.color, Color { red: 0x12, green: 0x34, blue: 0x56 });
        assert_eq!(style.font_size_px, 20);
    }

    #[test]
    fn inline_style_overrides_stylesheet() {
        let document = HtmlDocument::parse(
            r#"<p style="color: red; text-align: center">Hello</p>"#,
        );
        let element = document.first_element("p").unwrap();
        let sheet = StyleSheet::parse("p { color: blue; text-align: left; }");
        let style = sheet.style_for(element);

        assert_eq!(style.color, Color { red: 255, green: 0, blue: 0 });
        assert_eq!(style.text_align, TextAlign::Center);
    }

    #[test]
    fn ignores_unsupported_values_safely() {
        let document = HtmlDocument::parse("<span>Hello</span>");
        let element = document.first_element("span").unwrap();
        let sheet = StyleSheet::parse("span { position: fixed; color: nonsense; }");

        assert_eq!(sheet.style_for(element).display, Display::Inline);
        assert_eq!(sheet.style_for(element).color, Color { red: 0, green: 0, blue: 0 });
    }
}


/// Integer rectangle produced by the browser's first layout pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Content represented by a calculated layout box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutContent {
    Element(alloc::string::String),
    Text(alloc::string::String),
}

/// A box in the RustOS browser's initial block/inline layout tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutBox {
    pub content: LayoutContent,
    pub rect: LayoutRect,
    pub style: ComputedStyle,
    pub children: Vec<LayoutBox>,
}

/// Layout output for one HTML document and viewport width.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutDocument {
    pub viewport_width: u32,
    pub content_height: u32,
    pub children: Vec<LayoutBox>,
}

#[derive(Clone, Copy)]
struct FlowCursor {
    x: u32,
    y: u32,
    line_height: u32,
}

/// Calculates a simple software-renderer-friendly layout tree.
///
/// Supported behaviour: block stacking, basic inline text flow, character
/// wrapping, display:none, pixel width/height, uniform margin and padding.
/// Font metrics are intentionally approximate; this is not CSS 2.1 or browser
/// layout conformance.
pub fn calculate_layout(
    document: &HtmlDocument<'_>,
    stylesheet: &StyleSheet<'_>,
    viewport_width: u32,
) -> LayoutDocument {
    let viewport_width = viewport_width.max(1);
    let mut result = LayoutDocument {
        viewport_width,
        content_height: 0,
        children: Vec::new(),
    };
    let default_style = ComputedStyle::default();
    let mut cursor = FlowCursor {
        x: 0,
        y: 0,
        line_height: line_height_for(default_style),
    };

    for node in &document.children {
        match node {
            DomNode::Comment(_) => {}
            DomNode::Text(text) => {
                let fragments = layout_text_fragments(
                    text,
                    default_style,
                    0,
                    viewport_width,
                    &mut cursor,
                );
                result.children.extend(fragments);
            }
            DomNode::Element(element) => {
                let style = stylesheet.style_for(element);
                if style.display == Display::None {
                    continue;
                }

                if cursor.x != 0 {
                    cursor.y = cursor.y.saturating_add(cursor.line_height);
                    cursor.x = 0;
                    cursor.line_height = line_height_for(style);
                }

                if let Some(layout_box) =
                    layout_element_box(element, stylesheet, 0, cursor.y, viewport_width, 0)
                {
                    cursor.y = layout_box
                        .rect
                        .y
                        .saturating_add(layout_box.rect.height)
                        .saturating_add(u32::from(style.margin_px));
                    cursor.x = 0;
                    cursor.line_height = line_height_for(default_style);
                    result.children.push(layout_box);
                }
            }
        }
    }

    if cursor.x != 0 {
        cursor.y = cursor.y.saturating_add(cursor.line_height);
    }
    result.content_height = cursor.y;
    result
}

const MAX_LAYOUT_DEPTH: usize = 64;

fn layout_element_box(
    element: &Element<'_>,
    stylesheet: &StyleSheet<'_>,
    x: u32,
    y: u32,
    available_width: u32,
    depth: usize,
) -> Option<LayoutBox> {
    if depth >= MAX_LAYOUT_DEPTH {
        return None;
    }

    let style = stylesheet.style_for(element);
    if style.display == Display::None {
        return None;
    }

    let margin = u32::from(style.margin_px);
    let padding = u32::from(style.padding_px);
    let outer_available = available_width.saturating_sub(margin.saturating_mul(2)).max(1);
    let box_width = style
        .width_px
        .map(u32::from)
        .unwrap_or(outer_available)
        .min(outer_available)
        .max(1);
    let content_width = box_width.saturating_sub(padding.saturating_mul(2)).max(1);
    let content_x = x.saturating_add(margin).saturating_add(padding);
    let box_x = x.saturating_add(margin);
    let box_y = y.saturating_add(margin);
    let content_y = box_y.saturating_add(padding);
    let mut cursor = FlowCursor {
        x: content_x,
        y: content_y,
        line_height: line_height_for(style),
    };
    let mut children = Vec::new();

    for child in &element.children {
        match child {
            DomNode::Comment(_) => {}
            DomNode::Text(text) => {
                let fragments = layout_text_fragments(
                    text,
                    style,
                    content_x,
                    content_width,
                    &mut cursor,
                );
                children.extend(fragments);
            }
            DomNode::Element(child_element) => {
                let child_style = stylesheet.style_for(child_element);
                if child_style.display == Display::None {
                    continue;
                }

                if child_style.display == Display::Block {
                    if cursor.x != content_x {
                        cursor.y = cursor.y.saturating_add(cursor.line_height);
                        cursor.x = content_x;
                        cursor.line_height = line_height_for(style);
                    }

                    if let Some(child_box) = layout_element_box(
                        child_element,
                        stylesheet,
                        content_x,
                        cursor.y,
                        content_width,
                        depth + 1,
                    ) {
                        cursor.y = child_box
                            .rect
                            .y
                            .saturating_add(child_box.rect.height)
                            .saturating_add(u32::from(child_style.margin_px));
                        cursor.x = content_x;
                        cursor.line_height = line_height_for(style);
                        children.push(child_box);
                    }
                } else {
                    let text = child_element.text_content();
                    let start_x = cursor.x;
                    let start_y = cursor.y;
                    let fragments = layout_text_fragments(
                        &text,
                        child_style,
                        content_x,
                        content_width,
                        &mut cursor,
                    );

                    let mut right = start_x;
                    let mut bottom = start_y;
                    for fragment in &fragments {
                        right = right.max(
                            fragment.rect.x.saturating_add(fragment.rect.width),
                        );
                        bottom = bottom.max(
                            fragment.rect.y.saturating_add(fragment.rect.height),
                        );
                    }

                    children.push(LayoutBox {
                        content: LayoutContent::Element(alloc::string::String::from(child_element.name)),
                        rect: LayoutRect {
                            x: start_x,
                            y: start_y,
                            width: right.saturating_sub(start_x),
                            height: bottom.saturating_sub(start_y).max(
                                line_height_for(child_style),
                            ),
                        },
                        style: child_style,
                        children: fragments,
                    });
                }
            }
        }
    }

    if cursor.x != content_x {
        cursor.y = cursor.y.saturating_add(cursor.line_height);
    }

    let content_height = cursor.y.saturating_sub(content_y);
    let content_height = style.height_px.map(u32::from).unwrap_or(content_height);
    let box_height = content_height
        .saturating_add(padding.saturating_mul(2));

    Some(LayoutBox {
        content: LayoutContent::Element(alloc::string::String::from(element.name)),
        rect: LayoutRect {
            x: box_x,
            y: box_y,
            width: box_width,
            height: box_height,
        },
        style,
        children,
    })
}

fn layout_text_fragments(
    text: &str,
    style: ComputedStyle,
    content_x: u32,
    content_width: u32,
    cursor: &mut FlowCursor,
) -> Vec<LayoutBox> {
    let mut fragments = Vec::new();
    if text.is_empty() {
        return fragments;
    }

    let glyph_width = (u32::from(style.font_size_px).saturating_mul(3) / 5).max(1);
    let line_height = line_height_for(style);
    let right_edge = content_x.saturating_add(content_width.max(1));
    cursor.line_height = cursor.line_height.max(line_height);

    let mut line_start = 0usize;
    let mut line_origin = cursor.x;
    let mut line_width = 0u32;

    let mut emit_line = |start: usize, end: usize, x: u32, y: u32, width: u32| {
        if start < end {
            fragments.push(LayoutBox {
                content: LayoutContent::Text(alloc::string::String::from(&text[start..end])),
                rect: LayoutRect {
                    x,
                    y,
                    width: width.max(1),
                    height: line_height,
                },
                style,
                children: Vec::new(),
            });
        }
    };

    for (byte_index, character) in text.char_indices() {
        if character == '\n' {
            emit_line(line_start, byte_index, line_origin, cursor.y, line_width);
            cursor.y = cursor.y.saturating_add(line_height);
            cursor.x = content_x;
            line_origin = content_x;
            line_width = 0;
            line_start = byte_index + character.len_utf8();
            continue;
        }

        if line_width != 0
            && line_origin
                .saturating_add(line_width)
                .saturating_add(glyph_width)
                > right_edge
        {
            emit_line(line_start, byte_index, line_origin, cursor.y, line_width);
            cursor.y = cursor.y.saturating_add(line_height);
            line_origin = content_x;
            cursor.x = content_x;
            line_width = 0;
            line_start = byte_index;
        }

        line_width = line_width.saturating_add(glyph_width.min(content_width.max(1)));
    }

    emit_line(line_start, text.len(), line_origin, cursor.y, line_width);
    cursor.x = line_origin.saturating_add(line_width).min(right_edge);
    cursor.line_height = cursor.line_height.max(line_height);
    drop(emit_line);
    fragments
}

fn line_height_for(style: ComputedStyle) -> u32 {
    (u32::from(style.font_size_px).saturating_mul(5) / 4).max(1)
}

#[cfg(test)]
mod layout_tests {
    use super::{
        calculate_layout, HtmlDocument, LayoutContent, StyleSheet,
    };

    #[test]
    fn stacks_block_elements_vertically() {
        let document = HtmlDocument::parse(
            "<body><h1>Title</h1><p>First</p><p>Second</p></body>",
        );
        let layout = calculate_layout(&document, &StyleSheet::default(), 320);
        let body = &layout.children[0];

        assert_eq!(body.rect.width, 320);
        assert_eq!(body.children.len(), 3);

        let title = &body.children[0];
        let first = &body.children[1];
        let second = &body.children[2];

        assert!(title.rect.y < first.rect.y);
        assert!(first.rect.y < second.rect.y);
        assert!(layout.content_height >= body.rect.height);
    }

    #[test]
    fn omits_display_none_elements() {
        let document = HtmlDocument::parse(
            r#"<div><p id="hidden">Hidden</p><p>Visible</p></div>"#,
        );
        let stylesheet = StyleSheet::parse("#hidden { display: none; }");
        let layout = calculate_layout(&document, &stylesheet, 240);
        let container = &layout.children[0];

        assert_eq!(container.children.len(), 1);
        assert!(matches!(
            &container.children[0].content,
            LayoutContent::Element(name) if name == "p"
        ));
    }

    #[test]
    fn wraps_text_to_the_available_width() {
        let document = HtmlDocument::parse("<p>abcdefghij</p>");
        let layout = calculate_layout(&document, &StyleSheet::default(), 40);
        let paragraph = &layout.children[0];

        assert_eq!(paragraph.children.len(), 3);
        assert!(paragraph.rect.height >= 60);
    }

    #[test]
    fn applies_pixel_width_margin_and_padding() {
        let document = HtmlDocument::parse(
            r#"<div style="width: 120px; margin: 8px; padding: 4px">X</div>"#,
        );
        let layout = calculate_layout(&document, &StyleSheet::default(), 200);
        let element = &layout.children[0];

        assert_eq!(element.rect.x, 8);
        assert_eq!(element.rect.y, 8);
        assert_eq!(element.rect.width, 120);
        assert_eq!(element.style.padding_px, 4);
        assert!(element.rect.height >= 28);
    }

    #[test]
    fn applies_block_margins_only_once_between_siblings() {
        let document = HtmlDocument::parse(
            r#"<div><p style="margin: 8px">A</p><p style="margin: 8px">B</p></div>"#,
        );
        let layout = calculate_layout(&document, &StyleSheet::default(), 240);
        let container = &layout.children[0];
        let first = &container.children[0];
        let second = &container.children[1];

        let first_bottom = first.rect.y + first.rect.height;
        assert_eq!(second.rect.y, first_bottom + 16);
    }

    #[test]
    fn caps_layout_depth_for_deeply_nested_markup() {
        let mut html = alloc::string::String::new();
        for _ in 0..100 {
            html.push_str("<div>");
        }
        html.push_str("Text");
        for _ in 0..100 {
            html.push_str("</div>");
        }

        let document = HtmlDocument::parse(&html);
        let layout = calculate_layout(&document, &StyleSheet::default(), 240);

        assert!(!layout.children.is_empty());
    }

    #[test]
    fn wraps_inline_elements_without_losing_their_style() {
        let document = HtmlDocument::parse(
            r#"<p>Go <span style="color: red">Rust</span> now</p>"#,
        );
        let layout = calculate_layout(&document, &StyleSheet::default(), 200);
        let paragraph = &layout.children[0];
        let span = paragraph.children.iter().find(|child| {
            matches!(&child.content, LayoutContent::Element(name) if name == "span")
        }).unwrap();

        assert_eq!(span.style.color.red, 255);
        assert!(!span.children.is_empty());
    }
}
