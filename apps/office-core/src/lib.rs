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
}

fn block_text_mut(block: &mut Block) -> &mut String {
    match block {
        Block::Paragraph(text) | Block::Heading { text, .. } => text,
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, Document, DocumentError};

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
}
