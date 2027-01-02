#![no_std]

/// Commands supported by the first RustOS diagnostic shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Empty,
    Help,
    Info,
    Cpu,
    Memory,
    Devices,
    Graphics,
    Clear,
    Version,
    ListFiles,
    ReadFile,
    Disks,
    CreateFile,
    WriteFile,
    Unknown,
}

/// A fixed-capacity ASCII input line. It never allocates.
pub struct LineBuffer<const CAPACITY: usize> {
    bytes: [u8; CAPACITY],
    length: usize,
}

impl<const CAPACITY: usize> LineBuffer<CAPACITY> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; CAPACITY],
            length: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.length
    }

    pub const fn capacity(&self) -> usize {
        CAPACITY
    }

    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Appends one printable ASCII character, returning false when rejected.
    pub fn push_character(&mut self, character: char) -> bool {
        if !character.is_ascii() || self.length >= CAPACITY {
            return false;
        }

        let byte = character as u8;
        if !(0x20..=0x7E).contains(&byte) {
            return false;
        }

        self.bytes[self.length] = byte;
        self.length += 1;
        true
    }

    /// Removes the final character, if the line is not empty.
    pub fn backspace(&mut self) -> bool {
        if self.length == 0 {
            return false;
        }

        self.length -= 1;
        self.bytes[self.length] = 0;
        true
    }

    /// Clears the line without allocating.
    pub fn clear(&mut self) {
        self.bytes.fill(0);
        self.length = 0;
    }

    /// Returns the currently entered ASCII text.
    pub fn as_str(&self) -> &str {
        // push_character accepts ASCII only, so the active range is valid UTF-8.
        core::str::from_utf8(&self.bytes[..self.length]).unwrap_or("")
    }

    /// Returns the trimmed text after the command token, if present.
    pub fn argument(&self) -> Option<&str> {
        let input = trim_ascii_whitespace(&self.bytes[..self.length]);
        let separator = input.iter().position(|byte| byte.is_ascii_whitespace())?;
        let argument = trim_ascii_whitespace(&input[separator..]);
        if argument.is_empty() {
            return None;
        }
        core::str::from_utf8(argument).ok()
    }

    /// Classifies the first token without allocating or modifying the line.
    pub fn command(&self) -> Command {
        let input = trim_ascii_whitespace(&self.bytes[..self.length]);
        if input.is_empty() {
            return Command::Empty;
        }

        let command_end = input
            .iter()
            .position(|byte| byte.is_ascii_whitespace())
            .unwrap_or(input.len());
        let token = &input[..command_end];

        if equals_ascii_case_insensitive(token, b"help") {
            Command::Help
        } else if equals_ascii_case_insensitive(token, b"info") {
            Command::Info
        } else if equals_ascii_case_insensitive(token, b"cpu") {
            Command::Cpu
        } else if equals_ascii_case_insensitive(token, b"memory")
            || equals_ascii_case_insensitive(token, b"mem")
        {
            Command::Memory
        } else if equals_ascii_case_insensitive(token, b"devices")
            || equals_ascii_case_insensitive(token, b"pci")
        {
            Command::Devices
        } else if equals_ascii_case_insensitive(token, b"gpu")
            || equals_ascii_case_insensitive(token, b"graphics")
        {
            Command::Graphics
        } else if equals_ascii_case_insensitive(token, b"clear") {
            Command::Clear
        } else if equals_ascii_case_insensitive(token, b"version") {
            Command::Version
        } else if equals_ascii_case_insensitive(token, b"ls")
            || equals_ascii_case_insensitive(token, b"dir")
        {
            Command::ListFiles
        } else if equals_ascii_case_insensitive(token, b"cat")
            || equals_ascii_case_insensitive(token, b"type")
        {
            Command::ReadFile
        } else if equals_ascii_case_insensitive(token, b"disks") {
            Command::Disks
        } else if equals_ascii_case_insensitive(token, b"create") {
            Command::CreateFile
        } else if equals_ascii_case_insensitive(token, b"write") {
            Command::WriteFile
        } else {
            Command::Unknown
        }
    }
}

impl<const CAPACITY: usize> Default for LineBuffer<CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

fn trim_ascii_whitespace(mut input: &[u8]) -> &[u8] {
    while input.first().is_some_and(u8::is_ascii_whitespace) {
        input = &input[1..];
    }
    while input.last().is_some_and(u8::is_ascii_whitespace) {
        input = &input[..input.len() - 1];
    }
    input
}

fn equals_ascii_case_insensitive(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::{Command, LineBuffer};

    fn enter<const N: usize>(line: &mut LineBuffer<N>, value: &str) {
        for character in value.chars() {
            assert!(line.push_character(character));
        }
    }

    #[test]
    fn stores_ascii_without_heap_allocation() {
        let mut line = LineBuffer::<16>::new();
        enter(&mut line, "RustOS 1.0");
        assert_eq!(line.as_str(), "RustOS 1.0");
        assert_eq!(line.len(), 10);
        assert_eq!(line.capacity(), 16);
    }

    #[test]
    fn rejects_control_and_non_ascii_input() {
        let mut line = LineBuffer::<8>::new();
        assert!(!line.push_character('\n'));
        assert!(!line.push_character('\u{0416}'));
        assert!(line.is_empty());
    }

    #[test]
    fn refuses_input_after_capacity_is_reached() {
        let mut line = LineBuffer::<3>::new();
        enter(&mut line, "abc");
        assert!(!line.push_character('d'));
        assert_eq!(line.as_str(), "abc");
    }

    #[test]
    fn backspace_removes_only_the_last_character() {
        let mut line = LineBuffer::<8>::new();
        enter(&mut line, "help");
        assert!(line.backspace());
        assert_eq!(line.as_str(), "hel");
        assert!(line.backspace());
        assert!(line.backspace());
        assert!(line.backspace());
        assert!(!line.backspace());
        assert_eq!(line.as_str(), "");
    }

    #[test]
    fn command_names_are_case_insensitive() {
        let mut line = LineBuffer::<16>::new();
        enter(&mut line, "HeLp");
        assert_eq!(line.command(), Command::Help);

        line.clear();
        enter(&mut line, "CPU");
        assert_eq!(line.command(), Command::Cpu);
    }

    #[test]
    fn accepts_memory_alias_and_trims_outer_spaces() {
        let mut line = LineBuffer::<16>::new();
        enter(&mut line, "  mem  ");
        assert_eq!(line.command(), Command::Memory);

        line.clear();
        enter(&mut line, " memory ");
        assert_eq!(line.command(), Command::Memory);
    }

    #[test]
    fn recognizes_all_supported_commands() {
        let mut line = LineBuffer::<16>::new();
        for (text, expected) in [
            ("help", Command::Help),
            ("info", Command::Info),
            ("cpu", Command::Cpu),
            ("memory", Command::Memory),
            ("devices", Command::Devices),
            ("pci", Command::Devices),
            ("gpu", Command::Graphics),
            ("graphics", Command::Graphics),
            ("clear", Command::Clear),
            ("version", Command::Version),
            ("something", Command::Unknown),
        ] {
            line.clear();
            enter(&mut line, text);
            assert_eq!(line.command(), expected, "input: {text}");
        }
    }

    #[test]
    fn recognizes_file_commands_and_aliases() {
        let mut line = LineBuffer::<32>::new();
        for (text, expected) in [
            ("ls", Command::ListFiles),
            ("dir", Command::ListFiles),
            ("cat", Command::ReadFile),
            ("type", Command::ReadFile),
            ("LS /", Command::ListFiles),
            ("CAT note.txt", Command::ReadFile),
            ("disks", Command::Disks),
            ("create 0 NOTE.TXT text", Command::CreateFile),
            ("write 0 NOTE.TXT replacement", Command::WriteFile),
        ] {
            line.clear();
            enter(&mut line, text);
            assert_eq!(line.command(), expected, "input: {text}");
        }
    }

    #[test]
    fn extracts_trimmed_arguments_without_allocating() {
        let mut line = LineBuffer::<32>::new();
        enter(&mut line, "  CAT   docs/note.txt  ");
        assert_eq!(line.command(), Command::ReadFile);
        assert_eq!(line.argument(), Some("docs/note.txt"));

        line.clear();
        enter(&mut line, "ls");
        assert_eq!(line.argument(), None);
    }

    #[test]
    fn empty_and_whitespace_only_lines_are_empty_commands() {
        let mut line = LineBuffer::<8>::new();
        assert_eq!(line.command(), Command::Empty);
        enter(&mut line, "   ");
        assert_eq!(line.command(), Command::Empty);
    }

    #[test]
    fn clearing_resets_length_and_contents() {
        let mut line = LineBuffer::<8>::new();
        enter(&mut line, "help");
        line.clear();
        assert_eq!(line.len(), 0);
        assert_eq!(line.as_str(), "");
    }
}
