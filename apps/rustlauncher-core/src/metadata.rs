//! Bounded JSON and Minecraft version-manifest parsing for RustLauncher.
//!
//! This module deliberately has no networking or filesystem side effects. It
//! only turns untrusted manifest bytes into validated data structures.

extern crate alloc;

use alloc::{collections::BTreeSet, format, string::{String, ToString}, vec::Vec};

use crate::{contains_control, tokenize_legacy_game_arguments, validate_download_plan, DownloadArtifact, DownloadError, LegacyArgumentError};

pub const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_CONTAINER_ITEMS: usize = 100_000;
const MAX_STRING_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub fn as_str(&self) -> Option<&str> {
        match self { Self::String(value) => Some(value), _ => None }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(value) => value.parse::<u64>().ok(),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self { Self::Array(values) => Some(values), _ => None }
    }

    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self { Self::Object(entries) => Some(entries), _ => None }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(entries) => entries.iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonError {
    InputTooLarge,
    UnexpectedEnd,
    UnexpectedToken,
    InvalidUtf8,
    InvalidEscape,
    InvalidUnicode,
    InvalidNumber,
    TrailingData,
    DuplicateKey,
    DepthLimitExceeded,
    ItemLimitExceeded,
    StringLimitExceeded,
}

struct Parser<'a> {
    bytes: &'a [u8],
    cursor: usize,
    items: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self { bytes: input.as_bytes(), cursor: 0, items: 0 }
    }

    fn parse(mut self) -> Result<JsonValue, JsonError> {
        let value = self.value(0)?;
        self.whitespace();
        if self.cursor != self.bytes.len() { return Err(JsonError::TrailingData); }
        Ok(value)
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth > MAX_DEPTH { return Err(JsonError::DepthLimitExceeded); }
        self.whitespace();
        match self.peek().ok_or(JsonError::UnexpectedEnd)? {
            b'n' => { self.keyword(b"null")?; Ok(JsonValue::Null) }
            b't' => { self.keyword(b"true")?; Ok(JsonValue::Bool(true)) }
            b'f' => { self.keyword(b"false")?; Ok(JsonValue::Bool(false)) }
            b'"' => Ok(JsonValue::String(self.string()?)),
            b'[' => self.array(depth + 1),
            b'{' => self.object(depth + 1),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(JsonError::UnexpectedToken),
        }
    }

    fn array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.expect(b'[')?;
        self.whitespace();
        let mut values = Vec::new();
        if self.consume(b']') { return Ok(JsonValue::Array(values)); }

        loop {
            self.add_item()?;
            values.push(self.value(depth)?);
            self.whitespace();
            if self.consume(b']') { break; }
            self.expect(b',')?;
        }
        Ok(JsonValue::Array(values))
    }

    fn object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.expect(b'{')?;
        self.whitespace();
        let mut entries: Vec<(String, JsonValue)> = Vec::new();
        let mut keys = BTreeSet::new();
        if self.consume(b'}') { return Ok(JsonValue::Object(entries)); }

        loop {
            self.whitespace();
            if self.peek() != Some(b'"') { return Err(JsonError::UnexpectedToken); }
            let key = self.string()?;
            if !keys.insert(key.clone()) {
                return Err(JsonError::DuplicateKey);
            }
            self.whitespace();
            self.expect(b':')?;
            self.add_item()?;
            let value = self.value(depth)?;
            entries.push((key, value));
            self.whitespace();
            if self.consume(b'}') { break; }
            self.expect(b',')?;
        }
        Ok(JsonValue::Object(entries))
    }

    fn number(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.cursor;
        self.consume(b'-');
        match self.peek() {
            Some(b'0') => {
                self.cursor += 1;
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return Err(JsonError::InvalidNumber);
                }
            }
            Some(b'1'..=b'9') => {
                self.cursor += 1;
                while self.peek().is_some_and(|b| b.is_ascii_digit()) { self.cursor += 1; }
            }
            _ => return Err(JsonError::InvalidNumber),
        }
        if self.consume(b'.') {
            let digits = self.cursor;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) { self.cursor += 1; }
            if self.cursor == digits { return Err(JsonError::InvalidNumber); }
        }
        if self.peek().is_some_and(|b| b == b'e' || b == b'E') {
            self.cursor += 1;
            if self.peek().is_some_and(|b| b == b'+' || b == b'-') { self.cursor += 1; }
            let digits = self.cursor;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) { self.cursor += 1; }
            if self.cursor == digits { return Err(JsonError::InvalidNumber); }
        }
        let raw = core::str::from_utf8(&self.bytes[start..self.cursor])
            .map_err(|_| JsonError::InvalidUtf8)?;
        Ok(JsonValue::Number(raw.to_string()))
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.expect(b'"')?;
        let mut output = String::new();

        loop {
            let byte = self.peek().ok_or(JsonError::UnexpectedEnd)?;
            match byte {
                b'"' => {
                    self.cursor += 1;
                    if output.len() > MAX_STRING_BYTES { return Err(JsonError::StringLimitExceeded); }
                    return Ok(output);
                }
                b'\\' => {
                    self.cursor += 1;
                    let escape = self.peek().ok_or(JsonError::UnexpectedEnd)?;
                    self.cursor += 1;
                    match escape {
                        b'"' => output.push('"'),
                        b'\\' => output.push('\\'),
                        b'/' => output.push('/'),
                        b'b' => output.push('\u{0008}'),
                        b'f' => output.push('\u{000c}'),
                        b'n' => output.push('\n'),
                        b'r' => output.push('\r'),
                        b't' => output.push('\t'),
                        b'u' => {
                            let first = self.hex_quad()?;
                            let scalar = if (0xD800..=0xDBFF).contains(&first) {
                                if !self.consume(b'\\') || !self.consume(b'u') {
                                    return Err(JsonError::InvalidUnicode);
                                }
                                let second = self.hex_quad()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err(JsonError::InvalidUnicode);
                                }
                                0x10000 + (((first as u32 - 0xD800) << 10)
                                    | (second as u32 - 0xDC00))
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err(JsonError::InvalidUnicode);
                            } else {
                                first as u32
                            };
                            output.push(char::from_u32(scalar).ok_or(JsonError::InvalidUnicode)?);
                        }
                        _ => return Err(JsonError::InvalidEscape),
                    }
                }
                0x00..=0x1F => return Err(JsonError::UnexpectedToken),
                0x20..=0x7F => {
                    output.push(byte as char);
                    self.cursor += 1;
                }
                _ => {
                    let remainder = core::str::from_utf8(&self.bytes[self.cursor..])
                        .map_err(|_| JsonError::InvalidUtf8)?;
                    let character = remainder.chars().next().ok_or(JsonError::UnexpectedEnd)?;
                    output.push(character);
                    self.cursor += character.len_utf8();
                }
            }
            if output.len() > MAX_STRING_BYTES { return Err(JsonError::StringLimitExceeded); }
        }
    }

    fn hex_quad(&mut self) -> Result<u16, JsonError> {
        let mut value = 0_u16;
        for _ in 0..4 {
            let digit = self.peek().ok_or(JsonError::UnexpectedEnd)?;
            self.cursor += 1;
            let number = match digit {
                b'0'..=b'9' => digit - b'0',
                b'a'..=b'f' => digit - b'a' + 10,
                b'A'..=b'F' => digit - b'A' + 10,
                _ => return Err(JsonError::InvalidUnicode),
            };
            value = (value << 4) | number as u16;
        }
        Ok(value)
    }

    fn keyword(&mut self, keyword: &[u8]) -> Result<(), JsonError> {
        let end = self.cursor.checked_add(keyword.len()).ok_or(JsonError::UnexpectedEnd)?;
        if self.bytes.get(self.cursor..end) != Some(keyword) {
            return Err(JsonError::UnexpectedToken);
        }
        self.cursor = end;
        Ok(())
    }

    fn add_item(&mut self) -> Result<(), JsonError> {
        self.items = self.items.checked_add(1).ok_or(JsonError::ItemLimitExceeded)?;
        if self.items > MAX_CONTAINER_ITEMS { return Err(JsonError::ItemLimitExceeded); }
        Ok(())
    }

    fn whitespace(&mut self) {
        while self.peek().is_some_and(|b| matches!(b, b' ' | b'\n' | b'\r' | b'\t')) {
            self.cursor += 1;
        }
    }

    fn peek(&self) -> Option<u8> { self.bytes.get(self.cursor).copied() }

    fn consume(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) { self.cursor += 1; true } else { false }
    }

    fn expect(&mut self, expected: u8) -> Result<(), JsonError> {
        if self.consume(expected) { Ok(()) } else { Err(JsonError::UnexpectedToken) }
    }
}

pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    if input.len() > MAX_METADATA_BYTES { return Err(JsonError::InputTooLarge); }
    Parser::new(input).parse()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeClassifierMapping {
    pub os_name: String,
    /// Mojang may include the literal placeholder ${arch} in this value.
    pub classifier_template: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeClassifierDownload {
    pub classifier_name: String,
    pub artifact: DownloadArtifact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeLibraryMetadata {
    pub mappings: Vec<NativeClassifierMapping>,
    pub classifiers: Vec<NativeClassifierDownload>,
    pub excludes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeLibraryArtifact {
    pub artifact: DownloadArtifact,
    pub excludes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryMetadata {
    /// Some for ordinary Maven library jars; native-only libraries may omit it.
    pub artifact: Option<DownloadArtifact>,
    pub native: Option<NativeLibraryMetadata>,
    /// None means unconditional; Some([]) means no platform rule allows it.
    pub rules: Option<Vec<JsonValue>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MinecraftVersionMetadata {
    pub id: String,
    pub main_class: String,
    pub java_major_version: Option<u16>,
    pub asset_index_id: Option<String>,
    pub asset_index_download: Option<DownloadArtifact>,
    pub client_download: Option<DownloadArtifact>,
    pub library_downloads: Vec<LibraryMetadata>,
    pub jvm_arguments: Vec<JsonValue>,
    pub game_arguments: Vec<JsonValue>,
    pub legacy_game_arguments: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataError {
    InvalidJson(JsonError),
    MissingField,
    InvalidField,
    InvalidSha1,
    InvalidLegacyArguments(LegacyArgumentError),
    TooManyLibraries,
}

fn required_string<'a>(value: &'a JsonValue, key: &str) -> Result<&'a str, MetadataError> {
    value.get(key).and_then(JsonValue::as_str).filter(|text| !text.is_empty())
        .ok_or(MetadataError::MissingField)
}

fn optional_download(
    value: Option<&JsonValue>,
    path: String,
) -> Result<Option<DownloadArtifact>, MetadataError> {
    let Some(value) = value else { return Ok(None); };
    let url = required_string(value, "url")?.to_string();
    let sha1 = required_string(value, "sha1")?;
    let expected_sha1 = parse_sha1(sha1)?;
    let expected_size = value.get("size").map(|size| {
        size.as_u64().ok_or(MetadataError::InvalidField)
    }).transpose()?;

    Ok(Some(DownloadArtifact { relative_path: path, url, expected_size, expected_sha1 }))
}

pub fn parse_sha1(value: &str) -> Result<[u8; 20], MetadataError> {
    if value.len() != 40 { return Err(MetadataError::InvalidSha1); }
    let bytes = value.as_bytes();
    let mut output = [0_u8; 20];
    for index in 0..20 {
        let high = hex_nibble(bytes[index * 2]).ok_or(MetadataError::InvalidSha1)?;
        let low = hex_nibble(bytes[index * 2 + 1]).ok_or(MetadataError::InvalidSha1)?;
        output[index] = (high << 4) | low;
    }
    Ok(output)
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn valid_native_exclude(value: &str) -> bool {
    if value.is_empty() || value.starts_with('/') || value.starts_with('\\')
        || value.contains('\\') || contains_control(value) {
        return false;
    }
    let trimmed = value.trim_end_matches('/');
    !trimmed.is_empty()
        && trimmed.split('/').all(|segment| {
            !segment.is_empty() && segment != "." && segment != ".."
        })
}

fn parse_native_library_metadata(
    library: &JsonValue,
) -> Result<Option<NativeLibraryMetadata>, MetadataError> {
    let Some(natives) = library.get("natives") else { return Ok(None); };
    let mappings = natives.as_object().ok_or(MetadataError::InvalidField)?;
    let mut parsed_mappings = Vec::new();

    for (os_name, template) in mappings {
        let template = template.as_str().ok_or(MetadataError::InvalidField)?;
        if os_name.is_empty() || contains_control(os_name)
            || template.is_empty() || contains_control(template) {
            return Err(MetadataError::InvalidField);
        }
        parsed_mappings.push(NativeClassifierMapping {
            os_name: os_name.clone(),
            classifier_template: template.to_string(),
        });
    }

    let classifiers = library.get("downloads")
        .and_then(|downloads| downloads.get("classifiers"))
        .and_then(JsonValue::as_object)
        .ok_or(MetadataError::InvalidField)?;
    if classifiers.len() > 256 { return Err(MetadataError::InvalidField); }

    let mut parsed_classifiers = Vec::with_capacity(classifiers.len());
    for (classifier_name, value) in classifiers {
        if classifier_name.is_empty() || contains_control(classifier_name) {
            return Err(MetadataError::InvalidField);
        }
        let path = required_string(value, "path")?.to_string();
        let artifact = optional_download(Some(value), path)?.ok_or(MetadataError::InvalidField)?;
        parsed_classifiers.push(NativeClassifierDownload {
            classifier_name: classifier_name.clone(),
            artifact,
        });
    }

    let excludes = if let Some(extract) = library.get("extract") {
        match extract.get("exclude") {
            None => Vec::new(),
            Some(values) => {
                let values = values.as_array().ok_or(MetadataError::InvalidField)?;
                if values.len() > 1024 { return Err(MetadataError::InvalidField); }
                let mut parsed = Vec::with_capacity(values.len());
                for value in values {
                    let exclude = value.as_str().ok_or(MetadataError::InvalidField)?;
                    if !valid_native_exclude(exclude) {
                        return Err(MetadataError::InvalidField);
                    }
                    parsed.push(exclude.to_string());
                }
                parsed
            }
        }
    } else {
        Vec::new()
    };

    Ok(Some(NativeLibraryMetadata {
        mappings: parsed_mappings,
        classifiers: parsed_classifiers,
        excludes,
    }))
}

fn native_arch_suffix(architecture: &str) -> Option<&'static str> {
    match architecture {
        "x86_64" | "amd64" | "x86-64" => Some("64"),
        "x86" | "i386" | "i486" | "i586" | "i686" => Some("32"),
        "aarch64" | "arm64" => Some("arm64"),
        "arm" | "armv7" | "armv7l" => Some("32"),
        _ => None,
    }
}

fn argument_entries(value: Option<&JsonValue>) -> Result<Vec<JsonValue>, MetadataError> {
    let Some(value) = value else { return Ok(Vec::new()); };
    let entries = value.as_array().ok_or(MetadataError::InvalidField)?;
    if entries.iter().any(|entry| {
        !matches!(entry, JsonValue::String(_) | JsonValue::Object(_))
    }) {
        return Err(MetadataError::InvalidField);
    }
    Ok(entries.to_vec())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchFeatures {
    pub is_demo_user: bool,
    pub has_custom_resolution: bool,
    pub has_quick_plays_support: bool,
    pub is_quick_play_singleplayer: bool,
    pub is_quick_play_multiplayer: bool,
    pub is_quick_play_realms: bool,
}

impl LaunchFeatures {
    fn value(self, name: &str) -> Option<bool> {
        match name {
            "is_demo_user" => Some(self.is_demo_user),
            "has_custom_resolution" => Some(self.has_custom_resolution),
            "has_quick_plays_support" => Some(self.has_quick_plays_support),
            "is_quick_play_singleplayer" => Some(self.is_quick_play_singleplayer),
            "is_quick_play_multiplayer" => Some(self.is_quick_play_multiplayer),
            "is_quick_play_realms" => Some(self.is_quick_play_realms),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformOs {
    Windows,
    Linux,
    MacOs,
}

impl PlatformOs {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::MacOs => "osx",
        }
    }
}

/// Runtime facts used to evaluate Mojang's OS and feature rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlatformContext<'a> {
    pub os: PlatformOs,
    pub architecture: &'a str,
    pub os_version: &'a str,
    pub features: LaunchFeatures,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleEvaluationError {
    InvalidRule,
    InvalidRules,
    UnknownAction,
    UnknownFeature,
    UnsupportedVersionPattern,
    InvalidArgumentValue,
    UnknownNativeArchitecture,
    MissingNativeClassifier,
    RegexComplexityLimit,
}

fn version_pattern_matches(pattern: &str, version: &str) -> Result<bool, RuleEvaluationError> {
    let anchored = pattern.starts_with('^');
    let body = if anchored { &pattern[1..] } else { pattern };
    let mut prefix = String::new();
    let mut chars = body.chars().peekable();
    let mut tail = String::new();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            prefix.push(chars.next().ok_or(RuleEvaluationError::UnsupportedVersionPattern)?);
            continue;
        }
        if matches!(ch, '.' | '*' | '+' | '?' | '[' | ']' | '(' | ')' | '{' | '}' | '|' | '$' | '^') {
            tail.push(ch);
            tail.extend(chars);
            break;
        }
        prefix.push(ch);
    }

    match tail.as_str() {
        "" if anchored => Ok(version.starts_with(&prefix)),
        "" => Ok(version.contains(&prefix)),
        "$" if anchored => Ok(version == prefix),
        ".*" | ".*$" if anchored => Ok(version.starts_with(&prefix)),
        _ => Err(RuleEvaluationError::UnsupportedVersionPattern),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionManifestEntry {
    pub id: String,
    pub version_type: String,
    pub url: String,
    pub sha1: [u8; 20],
    pub release_time: String,
    pub updated_time: String,
    pub compliance_level: Option<u16>,
}

impl VersionManifestEntry {
    /// Converts the manifest entry to a checked download target.
    pub fn download_artifact(&self) -> DownloadArtifact {
        DownloadArtifact {
            relative_path: format!("version-manifests/{}.json", self.id),
            url: self.url.clone(),
            expected_size: None,
            expected_sha1: self.sha1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionManifest {
    pub latest_release_id: String,
    pub latest_snapshot_id: String,
    pub versions: Vec<VersionManifestEntry>,
}

impl VersionManifest {
    pub fn find(&self, id: &str) -> Option<&VersionManifestEntry> {
        self.versions.iter().find(|entry| entry.id == id)
    }

    pub fn latest_release(&self) -> Option<&VersionManifestEntry> {
        self.find(&self.latest_release_id)
    }

    pub fn latest_snapshot(&self) -> Option<&VersionManifestEntry> {
        self.find(&self.latest_snapshot_id)
    }

    pub fn version_ids(&self) -> impl Iterator<Item = &str> {
        self.versions.iter().map(|entry| entry.id.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionManifestError {
    InvalidJson(JsonError),
    InvalidRoot,
    MissingLatestVersion,
    InvalidEntry,
    InvalidVersionId,
    DuplicateVersionId,
    InvalidSha1,
    TooManyVersions,
}

fn valid_version_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+')
        })
}

pub fn parse_version_manifest(input: &str) -> Result<VersionManifest, VersionManifestError> {
    let root = parse_json(input).map_err(VersionManifestError::InvalidJson)?;
    if !matches!(root, JsonValue::Object(_)) { return Err(VersionManifestError::InvalidRoot); }

    let latest = root.get("latest").ok_or(VersionManifestError::MissingLatestVersion)?;
    let latest_release_id = required_string(latest, "release")
        .map_err(|_| VersionManifestError::MissingLatestVersion)?.to_string();
    let latest_snapshot_id = required_string(latest, "snapshot")
        .map_err(|_| VersionManifestError::MissingLatestVersion)?.to_string();

    let entries = root.get("versions")
        .and_then(JsonValue::as_array)
        .ok_or(VersionManifestError::InvalidRoot)?;
    if entries.len() > 100_000 { return Err(VersionManifestError::TooManyVersions); }

    let mut ids = BTreeSet::new();
    let mut versions = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = required_string(entry, "id")
            .map_err(|_| VersionManifestError::InvalidEntry)?.to_string();
        if !valid_version_id(&id) { return Err(VersionManifestError::InvalidVersionId); }
        if !ids.insert(id.clone()) { return Err(VersionManifestError::DuplicateVersionId); }

        let version_type = required_string(entry, "type")
            .map_err(|_| VersionManifestError::InvalidEntry)?.to_string();
        let url = required_string(entry, "url")
            .map_err(|_| VersionManifestError::InvalidEntry)?.to_string();
        let sha1 = parse_sha1(required_string(entry, "sha1")
            .map_err(|_| VersionManifestError::InvalidEntry)?)
            .map_err(|_| VersionManifestError::InvalidSha1)?;
        let release_time = required_string(entry, "releaseTime")
            .map_err(|_| VersionManifestError::InvalidEntry)?.to_string();
        let updated_time = required_string(entry, "time")
            .map_err(|_| VersionManifestError::InvalidEntry)?.to_string();
        let compliance_level = entry.get("complianceLevel").map(|value| {
            let level = value.as_u64().ok_or(VersionManifestError::InvalidEntry)?;
            u16::try_from(level).map_err(|_| VersionManifestError::InvalidEntry)
        }).transpose()?;

        versions.push(VersionManifestEntry {
            id,
            version_type,
            url,
            sha1,
            release_time,
            updated_time,
            compliance_level,
        });
    }

    if !ids.contains(&latest_release_id) || !ids.contains(&latest_snapshot_id) {
        return Err(VersionManifestError::MissingLatestVersion);
    }

    Ok(VersionManifest {
        latest_release_id,
        latest_snapshot_id,
        versions,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetIndexObject {
    pub logical_name: String,
    pub artifact: DownloadArtifact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetIndexMetadata {
    pub objects: Vec<AssetIndexObject>,
    pub total_size: u64,
    pub virtual_assets: bool,
    pub map_to_resources: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetIndexError {
    InvalidJson(JsonError),
    InvalidRoot,
    MissingObjects,
    InvalidObject,
    InvalidAssetName,
    InvalidHash,
    InvalidSize,
    TooManyObjects,
    TotalSizeOverflow,
    Download(DownloadError),
}

impl AssetIndexMetadata {
    /// Returns unique downloads; multiple logical names may point at one hash.
    pub fn download_plan(&self, trusted_hosts: &[&str]) -> Result<Vec<DownloadArtifact>, AssetIndexError> {
        let mut seen = BTreeSet::new();
        let mut downloads = Vec::new();

        for object in &self.objects {
            if seen.insert(object.artifact.relative_path.clone()) {
                downloads.push(object.artifact.clone());
            }
        }

        validate_download_plan(&downloads, trusted_hosts)
            .map_err(AssetIndexError::Download)?;
        Ok(downloads)
    }
}

/// Parses Mojang's asset index and computes content-addressed asset URLs.
/// Asset file contents are later checked against both declared size and SHA-1.
pub fn parse_asset_index(input: &str) -> Result<AssetIndexMetadata, AssetIndexError> {
    let root = parse_json(input).map_err(AssetIndexError::InvalidJson)?;
    if !matches!(root, JsonValue::Object(_)) { return Err(AssetIndexError::InvalidRoot); }

    let objects = root.get("objects")
        .and_then(JsonValue::as_object)
        .ok_or(AssetIndexError::MissingObjects)?;
    if objects.len() > 1_000_000 { return Err(AssetIndexError::TooManyObjects); }

    let mut parsed = Vec::with_capacity(objects.len());
    let mut total_size = 0_u64;

    for (name, value) in objects {
        if name.is_empty() || contains_control(name) {
            return Err(AssetIndexError::InvalidAssetName);
        }
        let hash_text = required_string(value, "hash")
            .map_err(|_| AssetIndexError::InvalidObject)?;
        let hash = parse_sha1(hash_text).map_err(|_| AssetIndexError::InvalidHash)?;
        let size = value.get("size").and_then(JsonValue::as_u64)
            .ok_or(AssetIndexError::InvalidSize)?;
        total_size = total_size.checked_add(size).ok_or(AssetIndexError::TotalSizeOverflow)?;

        let hash_hex = hash_text.to_ascii_lowercase();
        let prefix = &hash_hex[..2];
        let relative_path = format!("assets/objects/{prefix}/{hash_hex}");
        let url = format!("https://resources.download.minecraft.net/{prefix}/{hash_hex}");
        parsed.push(AssetIndexObject {
            logical_name: name.clone(),
            artifact: DownloadArtifact {
                relative_path,
                url,
                expected_size: Some(size),
                expected_sha1: hash,
            },
        });
    }

    let virtual_assets = root.get("virtual").is_some_and(|value| matches!(value, JsonValue::Bool(true)));
    let map_to_resources = root.get("map_to_resources")
        .is_some_and(|value| matches!(value, JsonValue::Bool(true)));

    Ok(AssetIndexMetadata {
        objects: parsed,
        total_size,
        virtual_assets,
        map_to_resources,
    })
}

#[cfg(test)]
mod version_manifest_tests {    #[test]
    fn parses_root_version_manifest_and_resolves_latest_entries() {
        let json = alloc::format!(r#"{{
            "latest":{{"release":"1.20.1","snapshot":"24w14a"}},
            "versions":[
                {{"id":"1.20.1","type":"release","url":"https://piston-meta.mojang.com/release.json","sha1":"{SHA1}","releaseTime":"2023-06-12T12:00:00+00:00","time":"2023-06-12T12:00:00+00:00","complianceLevel":1}},
                {{"id":"24w14a","type":"snapshot","url":"https://piston-meta.mojang.com/snapshot.json","sha1":"{SHA1}","releaseTime":"2024-04-02T12:00:00+00:00","time":"2024-04-02T12:00:00+00:00"}}
            ]
        }}"#);
        let manifest = parse_version_manifest(&json).unwrap();
        assert_eq!(manifest.latest_release().unwrap().id, "1.20.1");
        assert_eq!(manifest.latest_snapshot().unwrap().id, "24w14a");
        assert_eq!(manifest.find("24w14a").unwrap().version_type, "snapshot");
        assert_eq!(manifest.versions.len(), 2);

        let artifact = manifest.latest_release().unwrap().download_artifact();
        assert_eq!(artifact.relative_path, "version-manifests/1.20.1.json");
        assert_eq!(artifact.validate(&["piston-meta.mojang.com"]), Ok(()));
    }

    #[test]
    fn rejects_duplicate_or_unsafe_version_ids() {
        let duplicate = alloc::format!(r#"{{
            "latest":{{"release":"1.20.1","snapshot":"1.20.1"}},
            "versions":[
                {{"id":"1.20.1","type":"release","url":"https://piston-meta.mojang.com/a","sha1":"{SHA1}","releaseTime":"t","time":"t"}},
                {{"id":"1.20.1","type":"release","url":"https://piston-meta.mojang.com/b","sha1":"{SHA1}","releaseTime":"t","time":"t"}}
            ]
        }}"#);
        assert_eq!(parse_version_manifest(&duplicate), Err(VersionManifestError::DuplicateVersionId));

        let unsafe_id = alloc::format!(r#"{{
            "latest":{{"release":"../x","snapshot":"../x"}},
            "versions":[{{"id":"../x","type":"release","url":"https://piston-meta.mojang.com/a","sha1":"{SHA1}","releaseTime":"t","time":"t"}}]
        }}"#);
        assert_eq!(parse_version_manifest(&unsafe_id), Err(VersionManifestError::InvalidVersionId));
    }


    use super::*;

    const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn parses_json_strings_surrogates_numbers_and_nested_containers() {
        let value = parse_json(r#"{"name":"\uD83D\uDE80","n":25,"nested":[true,null,{"x":"ok"}]}"#).unwrap();
        assert_eq!(value.get("name").and_then(JsonValue::as_str), Some("🚀"));
        assert_eq!(value.get("n").and_then(JsonValue::as_u64), Some(25));
        assert!(matches!(value.get("nested").and_then(JsonValue::as_array), Some(items) if items.len() == 3));
    }

    #[test]
    fn rejects_invalid_json_and_duplicate_object_keys() {
        assert_eq!(parse_json(r#"{"key":1,"key":2}"#), Err(JsonError::DuplicateKey));
        assert_eq!(parse_json(r#"{"x":01}"#), Err(JsonError::InvalidNumber));
        assert_eq!(parse_json(r#"{"x":"unterminated}"#), Err(JsonError::UnexpectedEnd));
        assert_eq!(parse_json(r#"{"x":"\uD800"}"#), Err(JsonError::InvalidUnicode));
    }

    #[test]
    fn parses_sha1_hex_into_fixed_length_digest() {
        let digest = parse_sha1(SHA1).unwrap();
        assert_eq!(digest[0], 0x01);
        assert_eq!(digest[1], 0x23);
        assert_eq!(digest[19], 0x67);
        assert_eq!(parse_sha1("not-a-hash"), Err(MetadataError::InvalidSha1));
    }

    #[test]
    fn parses_a_modern_version_manifest_and_download_targets() {
        let json = alloc::format!(r#"{{
            "id":"26.1",
            "mainClass":"net.minecraft.client.main.Main",
            "javaVersion":{{"majorVersion":25}},
            "assetIndex":{{"id":"17","url":"https://resources.download.minecraft.net/index.json","sha1":"{SHA1}","size":50}},
            "downloads":{{"client":{{"url":"https://piston-data.mojang.com/client.jar","sha1":"{SHA1}","size":1000}}}},
            "arguments":{{
                "jvm":["-XstartOnFirstThread"],
                "game":["--username","${{auth_player_name}}",{{"rules":[],"value":"--demo"}}]
            }},
            "libraries":[{{"downloads":{{"artifact":{{"path":"org/example/a.jar","url":"https://libraries.minecraft.net/a.jar","sha1":"{SHA1}","size":500}}}}}}]
        }}"#);
        let parsed = parse_version_metadata(&json).unwrap();
        assert_eq!(parsed.id, "26.1");
        assert_eq!(parsed.java_major_version, Some(25));
        assert_eq!(parsed.asset_index_id.as_deref(), Some("17"));
        assert_eq!(parsed.client_download.as_ref().unwrap().relative_path, "versions/26.1/26.1.jar");
        assert_eq!(parsed.library_downloads.len(), 1);
        assert_eq!(parsed.jvm_arguments.len(), 1);
        assert_eq!(parsed.game_arguments.len(), 3);
    }

    #[test]
    fn parses_legacy_minecraft_arguments() {
        let json = r#"{
            "id":"1.8.9",
            "mainClass":"net.minecraft.client.main.Main",
            "minecraftArguments":"--username Player --gameDir \"save folder\"",
            "downloads":{"client":{"url":"https://launcher.mojang.com/client.jar","sha1":"0123456789abcdef0123456789abcdef01234567","size":9}}
        }"#;
        let parsed = parse_version_metadata(json).unwrap();
        assert_eq!(parsed.legacy_game_arguments.unwrap(),
            alloc::vec!["--username", "Player", "--gameDir", "save folder"]);
    }

    #[test]
    fn rejects_non_object_or_missing_required_fields() {
        assert_eq!(parse_version_metadata("[]"), Err(MetadataError::InvalidField));
        assert_eq!(
            parse_version_metadata(r#"{"id":"x"}"#),
            Err(MetadataError::MissingField),
        );
    }

    fn linux_platform() -> PlatformContext<'static> {
        PlatformContext {
            os: PlatformOs::Linux,
            architecture: "x86_64",
            os_version: "6.8.0",
            features: LaunchFeatures::default(),
        }
    }

    #[test]
    fn evaluates_ordered_os_rules_and_string_values() {
        let json = r#"[
            {"rules":[{"action":"allow","os":{"name":"windows"}}],"value":"--win"},
            {"rules":[{"action":"allow","os":{"name":"linux"}}],"value":["--linux","enabled"]},
            {"rules":[{"action":"allow"} ,{"action":"disallow","os":{"name":"linux","arch":"x86_64"}}],"value":"--blocked"}
        ]"#;
        let entries = parse_json(json).unwrap();
        let values = evaluate_argument_entries(entries.as_array().unwrap(), &linux_platform()).unwrap();
        assert_eq!(values, alloc::vec!["--linux", "enabled"]);
    }

    #[test]
    fn applies_feature_flags_and_last_matching_rule_wins() {
        let json = r#"[
            {"rules":[{"action":"allow","features":{"is_demo_user":true}}],"value":"--demo"},
            {"rules":[{"action":"allow","os":{"name":"linux"}},{"action":"disallow","features":{"has_custom_resolution":true}}],"value":"--resolution"}
        ]"#;
        let entries = parse_json(json).unwrap();
        let mut platform = linux_platform();
        platform.features.is_demo_user = true;
        platform.features.has_custom_resolution = true;
        let values = evaluate_argument_entries(entries.as_array().unwrap(), &platform).unwrap();
        assert_eq!(values, alloc::vec!["--demo"]);
    }

    #[test]
    fn matches_common_anchored_os_version_patterns() {
        assert!(version_pattern_matches(r"^10\.", "10.0.19045").unwrap());
        assert!(version_pattern_matches(r"^10\..*$", "10.0.19045").unwrap());
        assert!(!version_pattern_matches(r"^10\.", "11.0").unwrap());
        assert!(version_pattern_matches(r"^6\.8$", "6.8").unwrap());
    }

    #[test]
    fn rejects_unknown_features_and_unsupported_regex_constructs() {
        let json = r#"[{"rules":[{"action":"allow","features":{"future_flag":true}}],"value":"--future"}]"#;
        let entries = parse_json(json).unwrap();
        assert_eq!(
            evaluate_argument_entries(entries.as_array().unwrap(), &linux_platform()),
            Err(RuleEvaluationError::UnknownFeature),
        );
        assert_eq!(
            version_pattern_matches(r"^(10|11)\.", "10.0"),
            Err(RuleEvaluationError::UnsupportedVersionPattern),
        );
    }

    #[test]
    fn filters_library_downloads_using_platform_rules() {
        let json = alloc::format!(r#"{{
            "id":"1.20.1",
            "mainClass":"Main",
            "libraries":[
                {{"downloads":{{"artifact":{{"path":"linux/a.jar","url":"https://libraries.minecraft.net/a.jar","sha1":"{SHA1}","size":10}}}},"rules":[{{"action":"allow","os":{{"name":"linux"}}}}]}},
                {{"downloads":{{"artifact":{{"path":"win/a.jar","url":"https://libraries.minecraft.net/b.jar","sha1":"{SHA1}","size":10}}}},"rules":[{{"action":"allow","os":{{"name":"windows"}}}}]}}
            ]
        }}"#);
        let parsed = parse_version_metadata(&json).unwrap();
        let libraries = parsed.library_artifacts_for_platform(&linux_platform()).unwrap();
        assert_eq!(libraries.len(), 1);
        assert_eq!(libraries[0].relative_path, "linux/a.jar");
    }

    #[test]
    fn builds_a_trusted_download_plan_for_the_selected_platform() {
        let json = alloc::format!(r#"{{
            "id":"1.20.1",
            "mainClass":"Main",
            "assetIndex":{{"id":"15","url":"https://resources.download.minecraft.net/index.json","sha1":"{SHA1}","size":10}},
            "downloads":{{"client":{{"url":"https://piston-data.mojang.com/client.jar","sha1":"{SHA1}","size":10}}}},
            "libraries":[{{"downloads":{{"artifact":{{"path":"org/a.jar","url":"https://libraries.minecraft.net/a.jar","sha1":"{SHA1}","size":10}}}}}}]
        }}"#);
        let parsed = parse_version_metadata(&json).unwrap();
        let plan = parsed.download_plan_for_platform(
            &linux_platform(),
            &["resources.download.minecraft.net","piston-data.mojang.com","libraries.minecraft.net"],
        ).unwrap();
        assert_eq!(plan.len(), 3);
    }

    #[test]
    fn resolves_legacy_and_modern_arguments_for_current_platform() {
        let modern = r#"{
            "id":"1.20.1",
            "mainClass":"Main",
            "arguments":{"game":[
                "--user","${auth_player_name}",
                {"rules":[{"action":"allow","os":{"name":"linux"}}],"value":"--linux"}
            ]}
        }"#;
        let parsed = parse_version_metadata(modern).unwrap();
        let (_, args) = parsed.resolved_arguments(&linux_platform()).unwrap();
        assert_eq!(args, alloc::vec!["--user", "${auth_player_name}", "--linux"]);
    }

    #[test]
    fn parses_asset_index_and_builds_deduplicated_content_addressed_downloads() {
        let json = r#"{
            "virtual":true,
            "map_to_resources":true,
            "objects":{
                "minecraft/sounds/ambient/cave/cave1.ogg":{"hash":"0123456789abcdef0123456789abcdef01234567","size":12},
                "minecraft/sounds/ambient/cave/cave2.ogg":{"hash":"0123456789abcdef0123456789abcdef01234567","size":12},
                "minecraft/lang/en_us.json":{"hash":"89abcdef0123456789abcdef0123456789abcdef","size":100}
            }
        }"#;
        let index = parse_asset_index(json).unwrap();
        assert_eq!(index.objects.len(), 3);
        assert_eq!(index.total_size, 124);
        assert!(index.virtual_assets);
        assert!(index.map_to_resources);
        assert_eq!(
            index.objects[0].artifact.relative_path,
            "assets/objects/01/0123456789abcdef0123456789abcdef01234567",
        );
        let downloads = index.download_plan(&["resources.download.minecraft.net"]).unwrap();
        assert_eq!(downloads.len(), 2);
    }

    #[test]
    fn rejects_invalid_asset_hashes_and_missing_sizes() {
        let invalid_hash = r#"{"objects":{"bad":{"hash":"xyz","size":1}}}"#;
        assert_eq!(parse_asset_index(invalid_hash), Err(AssetIndexError::InvalidHash));

        let missing_size = r#"{"objects":{"bad":{"hash":"0123456789abcdef0123456789abcdef01234567"}}}"#;
        assert_eq!(parse_asset_index(missing_size), Err(AssetIndexError::InvalidSize));
    }

    #[test]
    fn parses_and_selects_native_only_libraries_for_linux() {
        let json = r#"{
            "id":"1.8.9",
            "mainClass":"net.minecraft.client.main.Main",
            "libraries":[{
                "name":"org.lwjgl.lwjgl:lwjgl-platform:2.9.4",
                "downloads":{"classifiers":{
                    "natives-linux-64":{
                        "path":"org/lwjgl/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-linux.jar",
                        "url":"https://libraries.minecraft.net/org/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-linux.jar",
                        "sha1":"0123456789abcdef0123456789abcdef01234567",
                        "size":100
                    },
                    "natives-windows-64":{
                        "path":"org/lwjgl/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-windows.jar",
                        "url":"https://libraries.minecraft.net/org/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-windows.jar",
                        "sha1":"0123456789abcdef0123456789abcdef01234567",
                        "size":101
                    }
                }},
                "natives":{"linux":"natives-linux-${arch}","windows":"natives-windows-${arch}"},
                "extract":{"exclude":["META-INF/"]},
                "rules":[{"action":"allow","os":{"name":"linux"}}]
            }]
        }"#;
        let parsed = parse_version_metadata(json).unwrap();
        assert_eq!(parsed.library_downloads.len(), 1);
        assert!(parsed.library_downloads[0].artifact.is_none());

        let selected = parsed.native_artifacts_for_platform(&linux_platform()).unwrap();
        assert_eq!(selected.len(), 1);
        assert!(selected[0].artifact.relative_path.ends_with("natives-linux.jar"));
        assert_eq!(selected[0].excludes, alloc::vec!["META-INF/"]);

        let plan = parsed.download_plan_for_platform(
            &linux_platform(),
            &["libraries.minecraft.net"],
        ).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0], selected[0].artifact);
    }

    #[test]
    fn rejects_native_classifier_for_unknown_architecture() {
        let json = r#"{
            "id":"1.8.9",
            "mainClass":"Main",
            "libraries":[{
                "downloads":{"classifiers":{
                    "natives-linux-64":{"path":"native.jar","url":"https://libraries.minecraft.net/native.jar","sha1":"0123456789abcdef0123456789abcdef01234567","size":1}
                }},
                "natives":{"linux":"natives-linux-${arch}"}
            }]
        }"#;
        let parsed = parse_version_metadata(json).unwrap();
        let mut platform = linux_platform();
        platform.architecture = "mips64";
        assert_eq!(
            parsed.native_artifacts_for_platform(&platform),
            Err(RuleEvaluationError::UnknownNativeArchitecture),
        );
    }

    #[test]
    fn rejects_unsafe_native_extraction_exclusions() {
        let json = r#"{
            "id":"1.8.9",
            "mainClass":"Main",
            "libraries":[{
                "downloads":{"classifiers":{
                    "natives-linux-64":{"path":"native.jar","url":"https://libraries.minecraft.net/native.jar","sha1":"0123456789abcdef0123456789abcdef01234567","size":1}
                }},
                "natives":{"linux":"natives-linux-64"},
                "extract":{"exclude":["../../outside"]}
            }]
        }"#;
        assert_eq!(parse_version_metadata(json), Err(MetadataError::InvalidField));
    }

    #[test]
    fn preserves_conditional_argument_objects_for_platform_rule_evaluation() {
        let json = r#"{
            "id":"1.20.1",
            "mainClass":"Main",
            "arguments":{"game":[{"rules":[{"action":"allow","os":{"name":"linux"}}],"value":["--demo"]}]}
        }"#;
        let parsed = parse_version_metadata(json).unwrap();
        assert!(matches!(parsed.game_arguments.first(), Some(JsonValue::Object(_))));
    }
}

fn rule_matches(
    rule: &JsonValue,
    platform: &PlatformContext<'_>,
) -> Result<(bool, bool), RuleEvaluationError> {
    if !matches!(rule, JsonValue::Object(_)) {
        return Err(RuleEvaluationError::InvalidRule);
    }
    let action = rule.get("action").and_then(JsonValue::as_str)
        .ok_or(RuleEvaluationError::InvalidRule)?;
    let allow = match action {
        "allow" => true,
        "disallow" => false,
        _ => return Err(RuleEvaluationError::UnknownAction),
    };

    let mut matches = true;
    if let Some(os) = rule.get("os") {
        if !matches!(os, JsonValue::Object(_)) {
            return Err(RuleEvaluationError::InvalidRule);
        }
        if let Some(name) = os.get("name") {
            let name = name.as_str().ok_or(RuleEvaluationError::InvalidRule)?;
            matches = matches && name == platform.os.name();
        }
        if let Some(architecture) = os.get("arch") {
            let architecture = architecture.as_str().ok_or(RuleEvaluationError::InvalidRule)?;
            if matches { matches = architecture == platform.architecture; }
        }
        if let Some(version) = os.get("version") {
            let version = version.as_str().ok_or(RuleEvaluationError::InvalidRule)?;
            if matches { matches = version_pattern_matches(version, platform.os_version)?; }
        }
    }

    if let Some(features) = rule.get("features") {
        let JsonValue::Object(features) = features else {
            return Err(RuleEvaluationError::InvalidRule);
        };
        for (name, expected) in features {
            let expected = match expected {
                JsonValue::Bool(value) => *value,
                _ => return Err(RuleEvaluationError::InvalidRule),
            };
            if matches {
                let actual = platform.features.value(name)
                    .ok_or(RuleEvaluationError::UnknownFeature)?;
                matches = actual == expected;
            }
        }
    }

    Ok((matches, allow))
}

fn evaluate_rules(
    rules: &[JsonValue],
    platform: &PlatformContext<'_>,
) -> Result<bool, RuleEvaluationError> {
    let mut allowed = false;
    for rule in rules {
        let (matches, allow) = rule_matches(rule, platform)?;
        if matches { allowed = allow; }
    }
    Ok(allowed)
}

fn conditional_entry_allowed(
    entry: &JsonValue,
    platform: &PlatformContext<'_>,
) -> Result<bool, RuleEvaluationError> {
    let JsonValue::Object(_) = entry else {
        return Err(RuleEvaluationError::InvalidRule);
    };
    match entry.get("rules") {
        None => Ok(true),
        Some(JsonValue::Array(rules)) => evaluate_rules(rules, platform),
        Some(_) => Err(RuleEvaluationError::InvalidRules),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestPlanError {
    Rule(RuleEvaluationError),
    Download(DownloadError),
}

/// High-level operations over already parsed version metadata.
impl MinecraftVersionMetadata {
    /// Returns only library artifacts whose ordered rules match this platform.
    pub fn library_artifacts_for_platform(
        &self,
        platform: &PlatformContext<'_>,
    ) -> Result<Vec<DownloadArtifact>, RuleEvaluationError> {
        let mut output = Vec::new();
        for library in &self.library_downloads {
            let allowed = match library.rules.as_deref() {
                None => true,
                Some(rules) => evaluate_rules(rules, platform)?,
            };
            if allowed {
                if let Some(artifact) = &library.artifact {
                    output.push(artifact.clone());
                }
            }
        }
        Ok(output)
    }

    /// Selects and resolves the platform's native archive from Mojang's
    /// classifier map. Unsupported architectures fail instead of silently
    /// launching without native libraries.
    pub fn native_artifacts_for_platform(
        &self,
        platform: &PlatformContext<'_>,
    ) -> Result<Vec<NativeLibraryArtifact>, RuleEvaluationError> {
        let mut output = Vec::new();
        for library in &self.library_downloads {
            let allowed = match library.rules.as_deref() {
                None => true,
                Some(rules) => evaluate_rules(rules, platform)?,
            };
            if !allowed { continue; }
            let Some(native) = &library.native else { continue; };
            let Some(mapping) = native.mappings.iter()
                .find(|mapping| mapping.os_name == platform.os.name()) else {
                continue;
            };
            let classifier_name = if mapping.classifier_template.contains("${arch}") {
                let suffix = native_arch_suffix(platform.architecture)
                    .ok_or(RuleEvaluationError::UnknownNativeArchitecture)?;
                mapping.classifier_template.replace("${arch}", suffix)
            } else {
                mapping.classifier_template.clone()
            };
            let classifier = native.classifiers.iter()
                .find(|item| item.classifier_name == classifier_name)
                .ok_or(RuleEvaluationError::MissingNativeClassifier)?;
            output.push(NativeLibraryArtifact {
                artifact: classifier.artifact.clone(),
                excludes: native.excludes.clone(),
            });
        }
        Ok(output)
    }

    /// Converts the manifest's modern or legacy arguments into plain argv lists.
    pub fn resolved_arguments(
        &self,
        platform: &PlatformContext<'_>,
    ) -> Result<(Vec<String>, Vec<String>), RuleEvaluationError> {
        let jvm = evaluate_argument_entries(&self.jvm_arguments, platform)?;
        let game = if self.game_arguments.is_empty() {
            self.legacy_game_arguments.clone().unwrap_or_default()
        } else {
            evaluate_argument_entries(&self.game_arguments, platform)?
        };
        Ok((jvm, game))
    }

    /// Combines the version JAR, asset index, and platform-specific libraries,
    /// then applies the exact trusted-host and path-traversal policy.
    pub fn download_plan_for_platform(
        &self,
        platform: &PlatformContext<'_>,
        trusted_hosts: &[&str],
    ) -> Result<Vec<DownloadArtifact>, ManifestPlanError> {
        let mut output = Vec::new();
        if let Some(asset_index) = &self.asset_index_download {
            output.push(asset_index.clone());
        }
        if let Some(client) = &self.client_download {
            output.push(client.clone());
        }
        output.extend(self.library_artifacts_for_platform(platform)
            .map_err(ManifestPlanError::Rule)?);
        output.extend(self.native_artifacts_for_platform(platform)
            .map_err(ManifestPlanError::Rule)?
            .into_iter()
            .map(|native| native.artifact));
        validate_download_plan(&output, trusted_hosts)
            .map_err(ManifestPlanError::Download)?;
        Ok(output)
    }
}

/// Expands modern JVM/game argument entries using Minecraft's ordered rule
/// semantics. The last matching rule determines allow/disallow. Unknown
/// features or unsupported version-regex constructs fail closed.
pub fn evaluate_argument_entries(
    entries: &[JsonValue],
    platform: &PlatformContext<'_>,
) -> Result<Vec<String>, RuleEvaluationError> {
    let mut output = Vec::new();
    for entry in entries {
        match entry {
            JsonValue::String(value) => output.push(value.clone()),
            JsonValue::Object(_) => {
                if !conditional_entry_allowed(entry, platform)? { continue; }
                let value = entry.get("value").ok_or(RuleEvaluationError::InvalidArgumentValue)?;
                match value {
                    JsonValue::String(value) => output.push(value.clone()),
                    JsonValue::Array(values) => {
                        for value in values {
                            let JsonValue::String(value) = value else {
                                return Err(RuleEvaluationError::InvalidArgumentValue);
                            };
                            output.push(value.clone());
                        }
                    }
                    _ => return Err(RuleEvaluationError::InvalidArgumentValue),
                }
            }
            _ => return Err(RuleEvaluationError::InvalidArgumentValue),
        }
    }
    Ok(output)
}

pub fn parse_version_metadata(input: &str) -> Result<MinecraftVersionMetadata, MetadataError> {
    let root = parse_json(input).map_err(MetadataError::InvalidJson)?;
    if !matches!(root, JsonValue::Object(_)) { return Err(MetadataError::InvalidField); }

    let id = required_string(&root, "id")?.to_string();
    let main_class = required_string(&root, "mainClass")?.to_string();

    let java_major_version = root.get("javaVersion")
        .map(|value| {
            let major = value.get("majorVersion")
                .and_then(JsonValue::as_u64)
                .ok_or(MetadataError::InvalidField)?;
            u16::try_from(major).map_err(|_| MetadataError::InvalidField)
        }).transpose()?;

    let asset_index_id = root.get("assetIndex")
        .map(|value| required_string(value, "id").map(ToString::to_string))
        .transpose()?;
    let asset_index_download = if let Some(asset_id) = asset_index_id.as_ref() {
        let path = format!("assets/indexes/{asset_id}.json");
        optional_download(root.get("assetIndex"), path)?
    } else {
        None
    };

    let version_path = format!("versions/{id}/{id}.jar");
    let client_download = optional_download(
        root.get("downloads").and_then(|downloads| downloads.get("client")),
        version_path,
    )?;

    let mut library_downloads = Vec::new();
    if let Some(libraries) = root.get("libraries") {
        let libraries = libraries.as_array().ok_or(MetadataError::InvalidField)?;
        for library in libraries {
            if library_downloads.len() >= 100_000 { return Err(MetadataError::TooManyLibraries); }
            let artifact = if let Some(value) = library
                .get("downloads")
                .and_then(|downloads| downloads.get("artifact")) {
                let path = required_string(value, "path")?.to_string();
                optional_download(Some(value), path)?
            } else {
                None
            };
            let native = parse_native_library_metadata(library)?;
            if artifact.is_none() && native.is_none() {
                continue;
            }
            let rules = library.get("rules").map(|value| {
                value.as_array().map(|items| items.to_vec()).ok_or(MetadataError::InvalidField)
            }).transpose()?;
            library_downloads.push(LibraryMetadata { artifact, native, rules });
        }
    }

    let arguments = root.get("arguments");
    let jvm_arguments = argument_entries(arguments.and_then(|value| value.get("jvm")))?;
    let modern_game_arguments = arguments.and_then(|value| value.get("game"));
    let game_arguments = argument_entries(modern_game_arguments)?;

    let legacy_game_arguments = if modern_game_arguments.is_none() {
        root.get("minecraftArguments").and_then(JsonValue::as_str)
            .map(tokenize_legacy_game_arguments)
            .transpose()
            .map_err(MetadataError::InvalidLegacyArguments)?
    } else {
        None
    };

    Ok(MinecraftVersionMetadata {
        id,
        main_class,
        java_major_version,
        asset_index_id,
        asset_index_download,
        client_download,
        library_downloads,
        jvm_arguments,
        game_arguments,
        legacy_game_arguments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn parses_json_strings_surrogates_numbers_and_nested_containers() {
        let value = parse_json(r#"{"name":"\uD83D\uDE80","n":25,"nested":[true,null,{"x":"ok"}]}"#).unwrap();
        assert_eq!(value.get("name").and_then(JsonValue::as_str), Some("🚀"));
        assert_eq!(value.get("n").and_then(JsonValue::as_u64), Some(25));
        assert!(matches!(value.get("nested").and_then(JsonValue::as_array), Some(items) if items.len() == 3));
    }

    #[test]
    fn rejects_invalid_json_and_duplicate_object_keys() {
        assert_eq!(parse_json(r#"{"key":1,"key":2}"#), Err(JsonError::DuplicateKey));
        assert_eq!(parse_json(r#"{"x":01}"#), Err(JsonError::InvalidNumber));
        assert_eq!(parse_json(r#"{"x":"unterminated}"#), Err(JsonError::UnexpectedEnd));
        assert_eq!(parse_json(r#"{"x":"\uD800"}"#), Err(JsonError::InvalidUnicode));
    }

    #[test]
    fn parses_sha1_hex_into_fixed_length_digest() {
        let digest = parse_sha1(SHA1).unwrap();
        assert_eq!(digest[0], 0x01);
        assert_eq!(digest[1], 0x23);
        assert_eq!(digest[19], 0x67);
        assert_eq!(parse_sha1("not-a-hash"), Err(MetadataError::InvalidSha1));
    }

    #[test]
    fn parses_a_modern_version_manifest_and_download_targets() {
        let json = alloc::format!(r#"{{
            "id":"26.1",
            "mainClass":"net.minecraft.client.main.Main",
            "javaVersion":{{"majorVersion":25}},
            "assetIndex":{{"id":"17","url":"https://resources.download.minecraft.net/index.json","sha1":"{SHA1}","size":50}},
            "downloads":{{"client":{{"url":"https://piston-data.mojang.com/client.jar","sha1":"{SHA1}","size":1000}}}},
            "arguments":{{
                "jvm":["-XstartOnFirstThread"],
                "game":["--username","${{auth_player_name}}",{{"rules":[],"value":"--demo"}}]
            }},
            "libraries":[{{"downloads":{{"artifact":{{"path":"org/example/a.jar","url":"https://libraries.minecraft.net/a.jar","sha1":"{SHA1}","size":500}}}}}}]
        }}"#);
        let parsed = parse_version_metadata(&json).unwrap();
        assert_eq!(parsed.id, "26.1");
        assert_eq!(parsed.java_major_version, Some(25));
        assert_eq!(parsed.asset_index_id.as_deref(), Some("17"));
        assert_eq!(parsed.client_download.as_ref().unwrap().relative_path, "versions/26.1/26.1.jar");
        assert_eq!(parsed.library_downloads.len(), 1);
        assert_eq!(parsed.jvm_arguments.len(), 1);
        assert_eq!(parsed.game_arguments.len(), 3);
    }

    #[test]
    fn parses_legacy_minecraft_arguments() {
        let json = r#"{
            "id":"1.8.9",
            "mainClass":"net.minecraft.client.main.Main",
            "minecraftArguments":"--username Player --gameDir \"save folder\"",
            "downloads":{"client":{"url":"https://launcher.mojang.com/client.jar","sha1":"0123456789abcdef0123456789abcdef01234567","size":9}}
        }"#;
        let parsed = parse_version_metadata(json).unwrap();
        assert_eq!(parsed.legacy_game_arguments.unwrap(),
            alloc::vec!["--username", "Player", "--gameDir", "save folder"]);
    }

    #[test]
    fn rejects_non_object_or_missing_required_fields() {
        assert_eq!(parse_version_metadata("[]"), Err(MetadataError::InvalidField));
        assert_eq!(
            parse_version_metadata(r#"{"id":"x"}"#),
            Err(MetadataError::MissingField),
        );
    }

    #[test]
    fn preserves_conditional_argument_objects_for_platform_rule_evaluation() {
        let json = r#"{
            "id":"1.20.1",
            "mainClass":"Main",
            "arguments":{"game":[{"rules":[{"action":"allow","os":{"name":"linux"}}],"value":["--demo"]}]}
        }"#;
        let parsed = parse_version_metadata(json).unwrap();
        assert!(matches!(parsed.game_arguments.first(), Some(JsonValue::Object(_))));
    }
}
