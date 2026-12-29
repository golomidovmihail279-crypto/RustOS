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
    for node in nodes {
        match node {
            DomNode::Text(text) => output.push_str(text),
            DomNode::Element(element) => append_text(&element.children, output),
            DomNode::Comment(_) => {}
        }
    }
}

fn find_element<'nodes, 'source>(
    nodes: &'nodes [DomNode<'source>],
    wanted: &str,
) -> Option<&'nodes Element<'source>> {
    for node in nodes {
        if let DomNode::Element(element) = node {
            if element.name.eq_ignore_ascii_case(wanted) {
                return Some(element);
            }

            if let Some(found) = find_element(&element.children, wanted) {
                return Some(found);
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
