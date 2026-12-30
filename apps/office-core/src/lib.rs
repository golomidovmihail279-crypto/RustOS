#![no_std]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The basic block types shared by the RustOS office applications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Paragraph(String),
    Heading { level: u8, text: String },
}

/// A lightweight editable document model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    title: String,
    blocks: Vec<Block>,
}

/// Errors returned by document editing operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentError {
    BlockOutOfRange,
    InvalidBlockType,
    InvalidTextRange,
}

/// Errors returned while reading or writing the native RustOS document format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentFormatError {
    InvalidMagic,
    UnsupportedVersion,
    Truncated,
    InvalidUtf8,
    LimitExceeded,
    InvalidBlock,
}

impl Document {
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_string(),
            blocks: Vec::new(),
        }
    }

    pub fn from_plain_text(title: &str, text: &str) -> Self {
        let mut document = Self::new(title);
        for line in text.split('\n') {
            document.blocks.push(Block::Paragraph(line.to_string()));
        }
        document
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn set_title(&mut self, title: &str) {
        self.title = title.to_string();
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn append_paragraph(&mut self, text: &str) {
        self.blocks.push(Block::Paragraph(text.to_string()));
    }

    pub fn append_heading(&mut self, level: u8, text: &str) {
        self.blocks.push(Block::Heading {
            level: level.clamp(1, 6),
            text: text.to_string(),
        });
    }

    pub fn plain_text(&self) -> String {
        let mut output = String::new();

        for (index, block) in self.blocks.iter().enumerate() {
            if index != 0 {
                output.push('\n');
            }

            match block {
                Block::Paragraph(text) | Block::Heading { text, .. } => {
                    output.push_str(text);
                }
            }
        }

        output
    }

    pub fn insert_text(
        &mut self,
        block_index: usize,
        byte_offset: usize,
        text: &str,
    ) -> Result<(), DocumentError> {
        let block = self
            .blocks
            .get_mut(block_index)
            .ok_or(DocumentError::BlockOutOfRange)?;

        let target = block_text_mut(block);
        if byte_offset > target.len() || !target.is_char_boundary(byte_offset) {
            return Err(DocumentError::InvalidTextRange);
        }

        target.insert_str(byte_offset, text);
        Ok(())
    }

    pub fn remove_text(
        &mut self,
        block_index: usize,
        start: usize,
        end: usize,
    ) -> Result<(), DocumentError> {
        let block = self
            .blocks
            .get_mut(block_index)
            .ok_or(DocumentError::BlockOutOfRange)?;

        let target = block_text_mut(block);
        if start > end
            || end > target.len()
            || !target.is_char_boundary(start)
            || !target.is_char_boundary(end)
        {
            return Err(DocumentError::InvalidTextRange);
        }

        target.replace_range(start..end, "");
        Ok(())
    }

    /// Encodes this document in the versioned RUSTDOC binary format.
    pub fn to_bytes(&self) -> Result<Vec<u8>, DocumentFormatError> {
        const MAX_TITLE_BYTES: usize = 4096;
        const MAX_BLOCKS: usize = 100_000;
        const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

        if self.title.len() > MAX_TITLE_BYTES || self.blocks.len() > MAX_BLOCKS {
            return Err(DocumentFormatError::LimitExceeded);
        }

        let mut output = Vec::new();
        output.extend_from_slice(b"RUSTDOC\0");
        output.extend_from_slice(&1_u16.to_le_bytes());
        push_length_prefixed(&mut output, self.title.as_bytes())?;
        output.extend_from_slice(&(self.blocks.len() as u32).to_le_bytes());

        for block in &self.blocks {
            match block {
                Block::Paragraph(text) => {
                    if text.len() > MAX_TEXT_BYTES {
                        return Err(DocumentFormatError::LimitExceeded);
                    }
                    output.push(0);
                    push_length_prefixed(&mut output, text.as_bytes())?;
                }
                Block::Heading { level, text } => {
                    if text.len() > MAX_TEXT_BYTES {
                        return Err(DocumentFormatError::LimitExceeded);
                    }
                    output.push(1);
                    output.push((*level).clamp(1, 6));
                    push_length_prefixed(&mut output, text.as_bytes())?;
                }
            }
        }

        Ok(output)
    }

    /// Decodes a document in the versioned RUSTDOC binary format.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DocumentFormatError> {
        const MAX_TITLE_BYTES: usize = 4096;
        const MAX_BLOCKS: usize = 100_000;
        const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

        let mut reader = Reader::new(bytes);
        if reader.take(8)? != b"RUSTDOC\0" {
            return Err(DocumentFormatError::InvalidMagic);
        }

        if reader.u16()? != 1 {
            return Err(DocumentFormatError::UnsupportedVersion);
        }

        let title = reader.string(MAX_TITLE_BYTES)?;
        let block_count = reader.u32()? as usize;
        if block_count > MAX_BLOCKS {
            return Err(DocumentFormatError::LimitExceeded);
        }

        let mut document = Self::new(title);
        for _ in 0..block_count {
            match reader.u8()? {
                0 => {
                    let text = reader.string(MAX_TEXT_BYTES)?;
                    document.append_paragraph(text);
                }
                1 => {
                    let level = reader.u8()?;
                    if !(1..=6).contains(&level) {
                        return Err(DocumentFormatError::InvalidBlock);
                    }
                    let text = reader.string(MAX_TEXT_BYTES)?;
                    document.append_heading(level, text);
                }
                _ => return Err(DocumentFormatError::InvalidBlock),
            }
        }

        if !reader.is_empty() {
            return Err(DocumentFormatError::InvalidBlock);
        }

        Ok(document)
    }
}

fn block_text_mut(block: &mut Block) -> &mut String {
    match block {
        Block::Paragraph(text) | Block::Heading { text, .. } => text,
    }
}

fn push_length_prefixed(
    output: &mut Vec<u8>,
    bytes: &[u8],
) -> Result<(), DocumentFormatError> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| DocumentFormatError::LimitExceeded)?;
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(bytes);
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], DocumentFormatError> {
        let end = self.cursor
            .checked_add(length)
            .ok_or(DocumentFormatError::Truncated)?;
        let result = self.bytes
            .get(self.cursor..end)
            .ok_or(DocumentFormatError::Truncated)?;
        self.cursor = end;
        Ok(result)
    }

    fn u8(&mut self) -> Result<u8, DocumentFormatError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, DocumentFormatError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, DocumentFormatError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn string(&mut self, maximum: usize) -> Result<&'a str, DocumentFormatError> {
        let length = self.u32()? as usize;
        if length > maximum {
            return Err(DocumentFormatError::LimitExceeded);
        }

        core::str::from_utf8(self.take(length)?)
            .map_err(|_| DocumentFormatError::InvalidUtf8)
    }

    fn is_empty(&self) -> bool {
        self.cursor == self.bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, Document, DocumentError, DocumentFormatError};

    #[test]
    fn loads_and_exports_plain_text() {
        let document = Document::from_plain_text("Notes", "First line\nSecond line");

        assert_eq!(document.title(), "Notes");
        assert_eq!(document.plain_text(), "First line\nSecond line");
    }

    #[test]
    fn edits_utf8_text_at_character_boundaries() {
        let mut document = Document::from_plain_text("Notes", "Привет");
        document.insert_text(0, "При".len(), ", мир").unwrap();

        assert_eq!(document.plain_text(), "При, мирвет");
    }

    #[test]
    fn rejects_offsets_inside_utf8_characters() {
        let mut document = Document::from_plain_text("Notes", "Я");

        assert_eq!(
            document.insert_text(0, 1, "!"),
            Err(DocumentError::InvalidTextRange)
        );
    }

    #[test]
    fn supports_headings() {
        let mut document = Document::new("Report");
        document.append_heading(9, "Title");
        document.append_paragraph("Body");

        assert_eq!(
            document.blocks(),
            &[
                Block::Heading {
                    level: 6,
                    text: "Title".into()
                },
                Block::Paragraph("Body".into())
            ]
        );
    }

    #[test]
    fn saves_and_loads_native_document_format() {
        let mut original = Document::new("Отчёт");
        original.append_heading(2, "Главная тема");
        original.append_paragraph("Текст документа");

        let encoded = original.to_bytes().unwrap();
        let decoded = Document::from_bytes(&encoded).unwrap();

        assert_eq!(decoded, original);
    }

    #[test]
    fn rejects_invalid_magic() {
        assert_eq!(
            Document::from_bytes(b"NOT A DOC"),
            Err(DocumentFormatError::InvalidMagic)
        );
    }

    #[test]
    fn rejects_truncated_document() {
        assert_eq!(
            Document::from_bytes(b"RUSTDOC\0\x01"),
            Err(DocumentFormatError::Truncated)
        );
    }

    #[test]
    fn rejects_invalid_utf8() {
        let bytes = [
            b'R', b'U', b'S', b'T', b'D', b'O', b'C', 0,
            1, 0,
            0, 0, 0, 0,
            1, 0, 0, 0,
            0,
            1, 0, 0, 0,
            0xFF,
        ];
        assert_eq!(
            Document::from_bytes(&bytes),
            Err(DocumentFormatError::InvalidUtf8)
        );
    }

    #[test]
    fn serializes_headings_with_valid_level() {
        let mut document = Document::new("Test");
        document.append_heading(2, "Heading");

        let decoded = Document::from_bytes(&document.to_bytes().unwrap()).unwrap();
        assert_eq!(
            decoded.blocks(),
            &[Block::Heading {
                level: 2,
                text: "Heading".into()
            }]
        );
    }
}


/// Physical page settings for the first RustOS Writer layout pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageSettings {
    pub page_width_px: u32,
    pub page_height_px: u32,
    pub margin_left_px: u32,
    pub margin_right_px: u32,
    pub margin_top_px: u32,
    pub margin_bottom_px: u32,
    pub character_width_px: u32,
    pub line_height_px: u32,
    pub paragraph_spacing_px: u32,
}

impl PageSettings {
    /// A4-like page at 96 DPI with 72-pixel margins.
    pub const fn a4() -> Self {
        Self {
            page_width_px: 794,
            page_height_px: 1123,
            margin_left_px: 72,
            margin_right_px: 72,
            margin_top_px: 72,
            margin_bottom_px: 72,
            character_width_px: 8,
            line_height_px: 20,
            paragraph_spacing_px: 8,
        }
    }

    pub const fn content_width_px(self) -> u32 {
        self.page_width_px
            .saturating_sub(self.margin_left_px)
            .saturating_sub(self.margin_right_px)
    }

    pub const fn content_height_px(self) -> u32 {
        self.page_height_px
            .saturating_sub(self.margin_top_px)
            .saturating_sub(self.margin_bottom_px)
    }
}

impl Default for PageSettings {
    fn default() -> Self {
        Self::a4()
    }
}

/// Errors from validating page geometry or laying out a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    EmptyPage,
    MarginsConsumePage,
    ZeroCharacterWidth,
    ZeroLineHeight,
    BlockLineTooTall,
}

/// One visible line in the Writer pagination result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutLine {
    pub block_index: usize,
    pub page_index: usize,
    pub line_index_on_page: usize,
    pub x_px: u32,
    pub y_px: u32,
    pub font_size_px: u16,
    pub text: String,
}

/// Paginated lines for a document. This stores geometry, not rendered pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaginatedDocument {
    pub page_count: usize,
    pub settings: PageSettings,
    pub lines: Vec<LayoutLine>,
}

impl PaginatedDocument {
    pub fn lines_on_page(&self, page_index: usize) -> impl Iterator<Item = &LayoutLine> {
        self.lines
            .iter()
            .filter(move |line| line.page_index == page_index)
    }
}

/// Calculates basic Writer line wrapping and page breaks.
///
/// Text is wrapped on whitespace where possible. Words longer than the line
/// capacity are split at Unicode scalar boundaries. Font metrics are
/// intentionally approximate; no glyph shaping or rasterization is performed.
pub fn paginate_document(
    document: &Document,
    settings: PageSettings,
) -> Result<PaginatedDocument, LayoutError> {
    if settings.page_width_px == 0 || settings.page_height_px == 0 {
        return Err(LayoutError::EmptyPage);
    }
    if settings.content_width_px() == 0 || settings.content_height_px() == 0 {
        return Err(LayoutError::MarginsConsumePage);
    }
    if settings.character_width_px == 0 {
        return Err(LayoutError::ZeroCharacterWidth);
    }
    if settings.line_height_px == 0 {
        return Err(LayoutError::ZeroLineHeight);
    }

    let max_columns = (settings.content_width_px() / settings.character_width_px).max(1);
    let bottom_limit = settings.page_height_px - settings.margin_bottom_px;
    let mut page_index = 0usize;
    let mut line_index_on_page = 0usize;
    let mut y_px = settings.margin_top_px;
    let mut lines = Vec::new();

    for (block_index, block) in document.blocks.iter().enumerate() {
        let (text, font_size_px, line_height_px) = match block {
            Block::Paragraph(text) => (
                text.as_str(),
                16_u16,
                settings.line_height_px,
            ),
            Block::Heading { level, text } => {
                let font_size = match level {
                    1 => 32_u16,
                    2 => 28_u16,
                    3 => 24_u16,
                    4 => 20_u16,
                    5 => 18_u16,
                    _ => 16_u16,
                };
                let heading_line_height =
                    (u32::from(font_size).saturating_mul(5) / 4).max(settings.line_height_px);
                (text.as_str(), font_size, heading_line_height)
            }
        };

        if line_height_px > settings.content_height_px() {
            return Err(LayoutError::BlockLineTooTall);
        }

        let scaled_character_width = settings
            .character_width_px
            .saturating_mul(u32::from(font_size_px))
            .saturating_add(15)
            / 16;
        let line_capacity = if font_size_px > 16 {
            (settings.content_width_px() / scaled_character_width.max(1)).max(1)
        } else {
            max_columns
        };

        let wrapped_lines = wrap_writer_text(text, line_capacity as usize);
        for line in wrapped_lines {
            if y_px.saturating_add(line_height_px) > bottom_limit {
                page_index = page_index.saturating_add(1);
                line_index_on_page = 0;
                y_px = settings.margin_top_px;
            }

            lines.push(LayoutLine {
                block_index,
                page_index,
                line_index_on_page,
                x_px: settings.margin_left_px,
                y_px,
                font_size_px,
                text: line,
            });

            line_index_on_page = line_index_on_page.saturating_add(1);
            y_px = y_px.saturating_add(line_height_px);
        }

        y_px = y_px.saturating_add(settings.paragraph_spacing_px);
    }

    Ok(PaginatedDocument {
        page_count: page_index.saturating_add(1).max(1),
        settings,
        lines,
    })
}

fn wrap_writer_text(text: &str, max_columns: usize) -> Vec<String> {
    let max_columns = max_columns.max(1);
    if text.is_empty() {
        return alloc::vec![String::new()];
    }

    let mut result = Vec::new();
    let mut current = String::new();
    let mut current_columns = 0usize;

    for word in text.split_whitespace() {
        let word_columns = word.chars().count();

        if current_columns != 0 && current_columns.saturating_add(1).saturating_add(word_columns) > max_columns {
            result.push(core::mem::take(&mut current));
            current_columns = 0;
        }

        if word_columns <= max_columns {
            if current_columns != 0 {
                current.push(' ');
                current_columns += 1;
            }
            current.push_str(word);
            current_columns = current_columns.saturating_add(word_columns);
            continue;
        }

        if current_columns != 0 {
            result.push(core::mem::take(&mut current));
            current_columns = 0;
        }

        for character in word.chars() {
            if current_columns == max_columns {
                result.push(core::mem::take(&mut current));
                current_columns = 0;
            }
            current.push(character);
            current_columns += 1;
        }
    }

    if current_columns != 0 {
        result.push(current);
    } else if result.is_empty() {
        result.push(String::new());
    }

    result
}

#[cfg(test)]
mod pagination_tests {
    use super::{
        paginate_document, Document, LayoutError, PageSettings,
    };

    fn narrow_settings() -> PageSettings {
        PageSettings {
            page_width_px: 120,
            page_height_px: 100,
            margin_left_px: 10,
            margin_right_px: 10,
            margin_top_px: 10,
            margin_bottom_px: 10,
            character_width_px: 10,
            line_height_px: 20,
            paragraph_spacing_px: 0,
        }
    }

    #[test]
    fn wraps_paragraphs_to_the_content_width() {
        let document = Document::from_plain_text("Test", "one two three four five");
        let layout = paginate_document(&document, narrow_settings()).unwrap();

        assert_eq!(layout.lines.len(), 3);
        assert_eq!(layout.lines[0].text, "one two");
        assert_eq!(layout.lines[1].text, "three four");
        assert_eq!(layout.lines[2].text, "five");
    }

    #[test]
    fn moves_lines_to_the_next_page_when_the_page_is_full() {
        let document = Document::from_plain_text(
            "Test",
            "one two three four five six seven eight nine",
        );
        let layout = paginate_document(&document, narrow_settings()).unwrap();

        assert_eq!(layout.page_count, 2);
        assert_eq!(layout.lines_on_page(0).count(), 4);
        assert_eq!(layout.lines_on_page(1).count(), 1);
        assert_eq!(layout.lines[4].y_px, 10);
    }

    #[test]
    fn assigns_larger_font_metrics_to_headings() {
        let mut document = Document::new("Test");
        document.append_heading(1, "Title");
        document.append_paragraph("Body");

        let layout = paginate_document(&document, narrow_settings()).unwrap();

        assert_eq!(layout.lines[0].font_size_px, 32);
        assert_eq!(layout.lines[1].font_size_px, 16);
        assert!(layout.lines[1].y_px > layout.lines[0].y_px);
    }

    #[test]
    fn splits_long_unicode_words_without_breaking_utf8() {
        let document = Document::from_plain_text("Test", "Приветмир");
        let settings = PageSettings {
            page_width_px: 80,
            page_height_px: 120,
            margin_left_px: 10,
            margin_right_px: 10,
            margin_top_px: 10,
            margin_bottom_px: 10,
            character_width_px: 10,
            line_height_px: 20,
            paragraph_spacing_px: 0,
        };

        let layout = paginate_document(&document, settings).unwrap();

        assert_eq!(layout.lines.len(), 2);
        assert_eq!(layout.lines[0].text, "Привет");
        assert_eq!(layout.lines[1].text, "мир");
    }

    #[test]
    fn rejects_page_settings_with_no_content_area() {
        let document = Document::new("Test");
        let settings = PageSettings {
            page_width_px: 100,
            page_height_px: 100,
            margin_left_px: 50,
            margin_right_px: 50,
            ..PageSettings::a4()
        };

        assert_eq!(
            paginate_document(&document, settings),
            Err(LayoutError::MarginsConsumePage)
        );
    }

    #[test]
    fn keeps_an_empty_document_as_one_empty_page() {
        let document = Document::new("Empty");
        let layout = paginate_document(&document, PageSettings::a4()).unwrap();

        assert_eq!(layout.page_count, 1);
        assert!(layout.lines.is_empty());
    }
}
