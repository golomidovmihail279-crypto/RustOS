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
