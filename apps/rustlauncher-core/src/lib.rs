#![no_std]

extern crate alloc;

pub mod metadata;
pub mod install;

use alloc::{format, string::{String, ToString}, vec::Vec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModLoader {
    Vanilla,
    Fabric,
    Forge,
    Quilt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameProfile {
    pub name: String,
    pub game_version: String,
    pub loader: ModLoader,
    /// Major version of the Java runtime selected for this profile.
    pub java_major_version: u16,
    pub java_executable: String,
    pub game_directory: String,
    pub min_memory_mb: u32,
    pub max_memory_mb: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileError {
    EmptyName,
    EmptyGameVersion,
    EmptyJavaExecutable,
    EmptyGameDirectory,
    InvalidPath,
    InvalidJavaMajor,
    InvalidMemoryRange,
    MemoryLimitExceeded,
}

impl GameProfile {
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.name.trim().is_empty() { return Err(ProfileError::EmptyName); }
        if self.game_version.trim().is_empty() { return Err(ProfileError::EmptyGameVersion); }
        if self.java_executable.trim().is_empty() { return Err(ProfileError::EmptyJavaExecutable); }
        if self.game_directory.trim().is_empty() { return Err(ProfileError::EmptyGameDirectory); }
        if contains_control(&self.java_executable) || contains_control(&self.game_directory) {
            return Err(ProfileError::InvalidPath);
        }
        if !(8..=99).contains(&self.java_major_version) {
            return Err(ProfileError::InvalidJavaMajor);
        }
        if self.min_memory_mb == 0 || self.max_memory_mb < self.min_memory_mb {
            return Err(ProfileError::InvalidMemoryRange);
        }
        // This is a configuration ceiling, not a promise that RAM is available.
        if self.max_memory_mb > 1_048_576 { return Err(ProfileError::MemoryLimitExceeded); }
        Ok(())
    }
}

fn contains_control(value: &str) -> bool {
    value.chars().any(|ch| ch.is_control())
}

/// Values resolved from the official version metadata and the installed files.
/// The metadata parser and downloader populate this structure in later layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchArtifacts {
    pub main_class: String,
    pub class_path: Vec<String>,
    /// Java major version declared by the selected version manifest.
    pub required_java_major_version: u16,
    pub jvm_arguments: Vec<String>,
    /// Already tokenized and filtered through the metadata's OS/feature rules.
    pub game_arguments: Vec<String>,
    pub assets_directory: String,
    pub asset_index: String,
    pub natives_directory: String,
    pub version_type: String,
}

#[derive(PartialEq, Eq)]
pub struct AccountSession {
    pub username: String,
    pub uuid: String,
    access_token: Vec<u8>,
    client_id: Option<String>,
    xuid: Option<String>,
}

impl AccountSession {
    pub fn new(username: String, uuid: String, access_token: String) -> Result<Self, LaunchError> {
        if username.trim().is_empty() || uuid.trim().is_empty() || access_token.is_empty() {
            return Err(LaunchError::InvalidAccountSession);
        }
        if contains_control(&username) || contains_control(&uuid) || contains_control(&access_token) {
            return Err(LaunchError::InvalidAccountSession);
        }
        Ok(Self { username, uuid, access_token: access_token.into_bytes(), client_id: None, xuid: None })
    }

    /// Adds Microsoft identity fields when the authentication provider returns them.
    pub fn with_microsoft_identity(
        mut self,
        client_id: String,
        xuid: String,
    ) -> Result<Self, LaunchError> {
        if client_id.trim().is_empty() || xuid.trim().is_empty()
            || contains_control(&client_id) || contains_control(&xuid) {
            return Err(LaunchError::InvalidAccountSession);
        }
        self.client_id = Some(client_id);
        self.xuid = Some(xuid);
        Ok(self)
    }
}

impl Drop for AccountSession {
    fn drop(&mut self) {
        // Clear the owned token bytes before releasing their allocation.
        self.access_token.fill(0);
    }
}

impl core::fmt::Debug for AccountSession {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AccountSession")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"[REDACTED]")
            .field("client_id", &self.client_id.as_ref().map(|_| "[REDACTED]"))
            .field("xuid", &self.xuid.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchError {
    InvalidProfile(ProfileError),
    InvalidAccountSession,
    IncompatibleJava,
    MissingMainClass,
    EmptyClassPath,
    InvalidArtifacts,
    MalformedPlaceholder,
    UnknownPlaceholder,
    MissingPlaceholderValue,
}

/// Expanded, shell-free JVM process request. The process service will execute
/// this argv vector directly; it must never concatenate it into a shell command.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub executable: String,
    pub working_directory: String,
    pub arguments: Vec<String>,
}

impl Drop for LaunchPlan {
    fn drop(&mut self) {
        let mut wipe_next = false;
        for argument in &mut self.arguments {
            let is_access_token_flag = argument == "--accessToken";
            if wipe_next || argument.starts_with("--accessToken=") {
                // SAFETY: Replacing every byte with ASCII NUL preserves UTF-8 validity.
                // The string is exclusively borrowed from this LaunchPlan during drop.
                unsafe { argument.as_bytes_mut().fill(0); }
            }
            wipe_next = is_access_token_flag;
        }
    }
}

impl core::fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut redact_next = false;
        let redacted: Vec<&str> = self.arguments.iter().map(|argument| {
            if redact_next {
                redact_next = false;
                "[REDACTED]"
            } else if argument == "--accessToken" {
                redact_next = true;
                argument.as_str()
            } else if argument.starts_with("--accessToken=") {
                "--accessToken=[REDACTED]"
            } else {
                argument.as_str()
            }
        }).collect();

        f.debug_struct("LaunchPlan")
            .field("executable", &self.executable)
            .field("working_directory", &self.working_directory)
            .field("arguments", &redacted)
            .finish()
    }
}

struct ArgumentContext<'a> {
    profile: &'a GameProfile,
    artifacts: &'a LaunchArtifacts,
    account: &'a AccountSession,
    class_path: &'a str,
}

impl ArgumentContext<'_> {
    fn value(&self, key: &str) -> Option<&str> {
        match key {
            "auth_player_name" => Some(&self.account.username),
            "version_name" => Some(&self.profile.game_version),
            "game_directory" => Some(&self.profile.game_directory),
            "assets_root" => Some(&self.artifacts.assets_directory),
            "assets_index_name" => Some(&self.artifacts.asset_index),
            "auth_uuid" => Some(&self.account.uuid),
            "auth_access_token" => core::str::from_utf8(&self.account.access_token).ok(),
            "user_type" => Some("msa"),
            "version_type" => Some(&self.artifacts.version_type),
            "natives_directory" => Some(&self.artifacts.natives_directory),
            "classpath" => Some(self.class_path),
            "classpath_separator" => Some(":"),
            "launcher_name" => Some("RustLauncher"),
            "launcher_version" => Some(env!("CARGO_PKG_VERSION")),
            "clientid" => self.account.client_id.as_deref(),
            "auth_xuid" => self.account.xuid.as_deref(),
            _ => None,
        }
    }
}

/// Errors while splitting the legacy minecraftArguments string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyArgumentError {
    UnclosedQuote,
    ControlCharacter,
}

/// Splits legacy launch metadata into argv entries without invoking a shell.
/// Quoted spaces remain part of one argument; ordinary path separators survive.
pub fn tokenize_legacy_game_arguments(
    input: &str,
) -> Result<Vec<String>, LegacyArgumentError> {
    if contains_control(input) {
        return Err(LegacyArgumentError::ControlCharacter);
    }

    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut characters = input.chars().peekable();
    let mut quoted = false;
    let mut token_started = false;

    while let Some(character) = characters.next() {
        match character {
            '\\' => match characters.peek() {
                Some(&'"') | Some(&'\\') => {
                    current.push(characters.next().unwrap_or('\\'));
                    token_started = true;
                }
                _ => {
                    current.push('\\');
                    token_started = true;
                }
            },
            '"' => {
                quoted = !quoted;
                token_started = true;
            }
            whitespace if whitespace.is_whitespace() && !quoted => {
                if token_started {
                    arguments.push(core::mem::take(&mut current));
                    token_started = false;
                }
            }
            other => {
                current.push(other);
                token_started = true;
            }
        }
    }

    if quoted { return Err(LegacyArgumentError::UnclosedQuote); }
    if token_started { arguments.push(current); }
    Ok(arguments)
}

fn expand_argument(value: &str, context: &ArgumentContext<'_>) -> Result<String, LaunchError> {
    let mut output = String::new();
    let mut remaining = value;

    loop {
        let Some(start) = remaining.find("${") else {
            output.push_str(remaining);
            break;
        };

        output.push_str(&remaining[..start]);
        let after_open = &remaining[start + 2..];
        let end = after_open.find('}').ok_or(LaunchError::MalformedPlaceholder)?;
        let key = &after_open[..end];
        let replacement = context.value(key).ok_or_else(|| {
            if key == "clientid" || key == "auth_xuid" {
                LaunchError::MissingPlaceholderValue
            } else {
                LaunchError::UnknownPlaceholder
            }
        })?;
        output.push_str(replacement);
        remaining = &after_open[end + 1..];
    }

    Ok(output)
}

impl LaunchPlan {
    pub fn build(
        profile: &GameProfile,
        artifacts: &LaunchArtifacts,
        account: &AccountSession,
    ) -> Result<Self, LaunchError> {
        profile.validate().map_err(LaunchError::InvalidProfile)?;

        if artifacts.main_class.trim().is_empty() || contains_control(&artifacts.main_class) {
            return Err(LaunchError::MissingMainClass);
        }
        if artifacts.class_path.is_empty() { return Err(LaunchError::EmptyClassPath); }
        if !(8..=99).contains(&artifacts.required_java_major_version) {
            return Err(LaunchError::InvalidArtifacts);
        }
        if profile.java_major_version != artifacts.required_java_major_version {
            return Err(LaunchError::IncompatibleJava);
        }
        if artifacts.assets_directory.is_empty() || artifacts.asset_index.is_empty()
            || artifacts.natives_directory.is_empty() || artifacts.version_type.is_empty()
            || contains_control(&artifacts.assets_directory)
            || contains_control(&artifacts.asset_index)
            || contains_control(&artifacts.natives_directory)
            || contains_control(&artifacts.version_type)
            || artifacts.class_path.iter().any(|path| path.is_empty() || contains_control(path))
            || artifacts.jvm_arguments.iter().any(|arg| contains_control(arg))
            || artifacts.game_arguments.iter().any(|arg| contains_control(arg)) {
            return Err(LaunchError::InvalidArtifacts);
        }

        let class_path = artifacts.class_path.join(":");
        let context = ArgumentContext { profile, artifacts, account, class_path: &class_path };
        let mut arguments = Vec::new();
        arguments.push(format!("-Xms{}M", profile.min_memory_mb));
        arguments.push(format!("-Xmx{}M", profile.max_memory_mb));

        let mut has_class_path = false;
        let mut has_native_path = false;
        for raw in &artifacts.jvm_arguments {
            if raw == "-cp" || raw == "-classpath" { has_class_path = true; }
            if raw.starts_with("-Djava.library.path=") { has_native_path = true; }
            arguments.push(expand_argument(raw, &context)?);
        }

        // Supply safe defaults when the version metadata omits these entries.
        if !has_native_path {
            arguments.push(format!("-Djava.library.path={}", artifacts.natives_directory));
        }
        if !has_class_path {
            arguments.push("-cp".to_string());
            arguments.push(class_path.clone());
        }
        arguments.push(artifacts.main_class.clone());

        for raw in &artifacts.game_arguments {
            arguments.push(expand_argument(raw, &context)?);
        }

        Ok(Self {
            executable: profile.java_executable.clone(),
            working_directory: profile.game_directory.clone(),
            arguments,
        })
    }
}

/// A download target supplied by trusted launcher metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadArtifact {
    pub relative_path: String,
    pub url: String,
    pub expected_size: Option<u64>,
    /// Mojang's version metadata commonly provides SHA-1 hashes for artifacts.
    pub expected_sha1: [u8; 20],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadError {
    EmptyPath,
    UnsafePath,
    InvalidUrl,
    UntrustedHost,
    DuplicatePath,
    EmptyHostPolicy,
}

/// Validates a download target before a network service is allowed to fetch it.
/// Hosts are exact matches; wildcard and suffix matching are intentionally absent.
impl DownloadArtifact {
    pub fn validate(&self, trusted_hosts: &[&str]) -> Result<(), DownloadError> {
        if self.relative_path.is_empty() { return Err(DownloadError::EmptyPath); }
        if self.relative_path.starts_with('/')
            || self.relative_path.starts_with('\\')
            || self.relative_path.contains('\\')
            || contains_control(&self.relative_path) {
            return Err(DownloadError::UnsafePath);
        }
        for segment in self.relative_path.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(DownloadError::UnsafePath);
            }
        }
        if trusted_hosts.is_empty() { return Err(DownloadError::EmptyHostPolicy); }
        let Some(authority_and_path) = self.url.strip_prefix("https://") else {
            return Err(DownloadError::InvalidUrl);
        };
        let authority = authority_and_path.split('/').next().unwrap_or("");
        let path_and_more = &authority_and_path[authority.len()..];
        if authority.is_empty() || authority.contains('@') || authority.contains(':')
            || contains_control(&self.url) || self.url.chars().any(|ch| ch.is_whitespace())
            || contains_control(authority) || authority.bytes().any(|b| b.is_ascii_uppercase())
            || !path_and_more.starts_with('/') {
            return Err(DownloadError::InvalidUrl);
        }
        if !trusted_hosts.iter().any(|host| *host == authority) {
            return Err(DownloadError::UntrustedHost);
        }
        Ok(())
    }
}

/// Platform service that inspects a completed file without trusting the HTTP response.
pub trait ArtifactIntegrityProvider {
    type Error;

    fn file_size(&mut self, relative_path: &str) -> Result<u64, Self::Error>;
    fn sha1_file(&mut self, relative_path: &str) -> Result<[u8; 20], Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactVerificationError<E> {
    Storage(E),
    SizeMismatch,
    Sha1Mismatch,
}

/// A downloaded artifact is not accepted until its on-disk size and SHA-1 match
/// the metadata. The filesystem layer supplies the actual file hashing routine.
pub fn verify_downloaded_artifact<V: ArtifactIntegrityProvider>(
    artifact: &DownloadArtifact,
    verifier: &mut V,
) -> Result<(), ArtifactVerificationError<V::Error>> {
    if let Some(expected_size) = artifact.expected_size {
        let actual_size = verifier.file_size(&artifact.relative_path)
            .map_err(ArtifactVerificationError::Storage)?;
        if actual_size != expected_size {
            return Err(ArtifactVerificationError::SizeMismatch);
        }
    }

    let actual_sha1 = verifier.sha1_file(&artifact.relative_path)
        .map_err(ArtifactVerificationError::Storage)?;
    if actual_sha1 != artifact.expected_sha1 {
        return Err(ArtifactVerificationError::Sha1Mismatch);
    }
    Ok(())
}

/// Validates all planned destinations and rejects duplicate output paths.
/// Incremental SHA-1 implementation used only to verify Minecraft artifacts
/// against hashes published in version and asset metadata. SHA-1 is not used
/// for passwords, signatures, or any security-sensitive authentication.
#[derive(Clone, Debug)]
pub struct Sha1 {
    state: [u32; 5],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Sha1 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x67452301,
                0xEFCDAB89,
                0x98BADCFE,
                0x10325476,
                0xC3D2E1F0,
            ],
            buffer: [0; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    pub fn update(&mut self, mut input: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(input.len() as u64);

        if self.buffer_len != 0 {
            let available = 64 - self.buffer_len;
            let copied = available.min(input.len());
            self.buffer[self.buffer_len..self.buffer_len + copied]
                .copy_from_slice(&input[..copied]);
            self.buffer_len += copied;
            input = &input[copied..];

            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }

        while input.len() >= 64 {
            let (block, remainder) = input.split_at(64);
            let mut fixed = [0_u8; 64];
            fixed.copy_from_slice(block);
            self.compress(&fixed);
            input = remainder;
        }

        if !input.is_empty() {
            self.buffer[..input.len()].copy_from_slice(input);
            self.buffer_len = input.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 20] {
        let bit_length = self.total_bytes.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffer = [0; 64];
            self.buffer_len = 0;
        }

        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_length.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut digest = [0_u8; 20];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut words = [0_u32; 80];
        for (index, chunk) in block.chunks_exact(4).enumerate() {
            words[index] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for index in 16..80 {
            words[index] = (words[index - 3]
                ^ words[index - 8]
                ^ words[index - 14]
                ^ words[index - 16])
                .rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (index, word) in words.iter().enumerate() {
            let (function, constant) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temporary = a.rotate_left(5)
                .wrapping_add(function)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temporary;
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

impl Default for Sha1 {
    fn default() -> Self { Self::new() }
}

pub fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut hasher = Sha1::new();
    hasher.update(input);
    hasher.finalize()
}

pub fn validate_download_plan(
    artifacts: &[DownloadArtifact],
    trusted_hosts: &[&str],
) -> Result<(), DownloadError> {
    for (index, artifact) in artifacts.iter().enumerate() {
        artifact.validate(trusted_hosts)?;
        if artifacts[..index].iter().any(|previous| previous.relative_path == artifact.relative_path) {
            return Err(DownloadError::DuplicatePath);
        }
    }
    Ok(())
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> GameProfile {
        GameProfile {
            name: "Survival".into(),
            game_version: "1.8.9".into(),
            loader: ModLoader::Vanilla,
            java_major_version: 8,
            java_executable: "/runtime/java8/bin/java".into(),
            game_directory: "/home/user/.rustos/minecraft".into(),
            min_memory_mb: 512,
            max_memory_mb: 2048,
        }
    }

    fn artifacts() -> LaunchArtifacts {
        LaunchArtifacts {
            main_class: "net.minecraft.client.main.Main".into(),
            class_path: alloc::vec!["libraries/client.jar".into(), "versions/client.jar".into()],
            required_java_major_version: 8,
            jvm_arguments: alloc::vec!["-Djava.library.path=${natives_directory}".into(), "-cp".into(), "${classpath}".into()],
            game_arguments: alloc::vec![
                "--username".into(), "${auth_player_name}".into(),
                "--version".into(), "${version_name}".into(),
                "--gameDir".into(), "${game_directory}".into(),
                "--assetsDir".into(), "${assets_root}".into(),
                "--assetIndex".into(), "${assets_index_name}".into(),
                "--uuid".into(), "${auth_uuid}".into(),
                "--accessToken".into(), "${auth_access_token}".into(),
                "--userType".into(), "${user_type}".into(),
                "--versionType".into(), "${version_type}".into(),
            ],
            assets_directory: "assets".into(),
            asset_index: "1.8".into(),
            natives_directory: "natives".into(),
            version_type: "release".into(),
        }
    }

    fn account() -> AccountSession {
        AccountSession::new(
            "Player".into(),
            "00000000-0000-0000-0000-000000000000".into(),
            "secret-token".into(),
        ).unwrap()
    }

    #[test]
    fn legacy_argument_tokenizer_preserves_quoted_spaces() {
        let tokens = tokenize_legacy_game_arguments(
            r#"--username "Player Name" --gameDir "save folder""#,
        ).unwrap();
        assert_eq!(tokens, alloc::vec![
            "--username", "Player Name", "--gameDir", "save folder"
        ]);
    }

    #[test]
    fn legacy_argument_tokenizer_preserves_windows_paths_and_escaped_quotes() {
        let tokens = tokenize_legacy_game_arguments(
            r#"--gameDir "C:\Games\Minecraft" --custom "a\"b""#,
        ).unwrap();
        assert_eq!(tokens[1], r"C:\Games\Minecraft");
        assert_eq!(tokens[3], r#"a"b"#);
    }

    #[test]
    fn legacy_argument_tokenizer_rejects_unclosed_quotes_and_controls() {
        assert_eq!(
            tokenize_legacy_game_arguments(r#"--gameDir "unfinished"#),
            Err(LegacyArgumentError::UnclosedQuote),
        );
        assert_eq!(
            tokenize_legacy_game_arguments("--username Player\n--version 1.8.9"),
            Err(LegacyArgumentError::ControlCharacter),
        );
    }

    #[test]
    fn builds_manifest_arguments_without_shell_interpolation() {
        let mut p = profile();
        p.game_directory = "/games/Minecraft; do-not-run".into();
        let plan = LaunchPlan::build(&p, &artifacts(), &account()).unwrap();
        assert_eq!(plan.working_directory, "/games/Minecraft; do-not-run");
        assert!(plan.arguments.iter().any(|arg| arg == "/games/Minecraft; do-not-run"));
        assert!(!plan.arguments.iter().any(|arg| arg == "do-not-run"));
        assert!(plan.arguments.iter().any(|arg| arg == "secret-token"));
    }

    #[test]
    fn accepts_the_java_major_declared_by_the_version_manifest() {
        let mut p = profile();
        p.game_version = "26.1".into();
        p.java_major_version = 25;
        let mut a = artifacts();
        a.required_java_major_version = 25;
        assert!(LaunchPlan::build(&p, &a, &account()).is_ok());
    }

    #[test]
    fn rejects_a_runtime_that_does_not_match_manifest_java_requirement() {
        let mut p = profile();
        p.java_major_version = 21;
        let mut a = artifacts();
        a.required_java_major_version = 25;
        assert_eq!(LaunchPlan::build(&p, &a, &account()), Err(LaunchError::IncompatibleJava));
    }

    #[test]
    fn rejects_invalid_heap_ranges() {
        let mut p = profile();
        p.min_memory_mb = 2048;
        p.max_memory_mb = 1024;
        assert_eq!(p.validate(), Err(ProfileError::InvalidMemoryRange));
    }

    #[test]
    fn rejects_unbounded_heap_requests() {
        let mut p = profile();
        p.max_memory_mb = 1_048_577;
        assert_eq!(p.validate(), Err(ProfileError::MemoryLimitExceeded));
    }

    #[test]
    fn rejects_unknown_manifest_placeholders() {
        let mut a = artifacts();
        a.game_arguments.push("${unknown_placeholder}".into());
        assert_eq!(LaunchPlan::build(&profile(), &a, &account()), Err(LaunchError::UnknownPlaceholder));
    }

    #[test]
    fn requires_optional_microsoft_identity_for_its_placeholders() {
        let mut a = artifacts();
        a.game_arguments.push("${auth_xuid}".into());
        assert_eq!(LaunchPlan::build(&profile(), &a, &account()), Err(LaunchError::MissingPlaceholderValue));

        let signed_in = account().with_microsoft_identity("client-id".into(), "xuid".into()).unwrap();
        assert!(LaunchPlan::build(&profile(), &a, &signed_in).is_ok());
    }

    #[test]
    fn debug_output_redacts_access_tokens() {
        let session = account();
        let session_debug = alloc::format!("{:?}", session);
        assert!(session_debug.contains("[REDACTED]"));
        assert!(!session_debug.contains("secret-token"));

        let mut launch_artifacts = artifacts();
        launch_artifacts.game_arguments.push("--accessToken=${auth_access_token}".into());
        let plan = LaunchPlan::build(&profile(), &launch_artifacts, &session).unwrap();
        let plan_debug = alloc::format!("{:?}", plan);
        assert!(plan_debug.contains("[REDACTED]"));
        assert!(!plan_debug.contains("secret-token"));
    }

    #[test]
    fn rejects_malformed_placeholders() {
        let mut a = artifacts();
        a.game_arguments.push("${auth_uuid".into());
        assert_eq!(LaunchPlan::build(&profile(), &a, &account()), Err(LaunchError::MalformedPlaceholder));
    }

    #[test]
    fn rejects_control_characters_in_process_paths() {
        let mut p = profile();
        p.java_executable = "/runtime/java\nmalicious".into();
        assert_eq!(p.validate(), Err(ProfileError::InvalidPath));
    }

    #[test]
    fn sha1_matches_standard_empty_and_abc_vectors() {
        assert_eq!(
            sha1_digest(b""),
            [
                0xda,0x39,0xa3,0xee,0x5e,0x6b,0x4b,0x0d,0x32,0x55,
                0xbf,0xef,0x95,0x60,0x18,0x90,0xaf,0xd8,0x07,0x09,
            ],
        );
        assert_eq!(
            sha1_digest(b"abc"),
            [
                0xa9,0x99,0x3e,0x36,0x47,0x06,0x81,0x6a,0xba,0x3e,
                0x25,0x71,0x78,0x50,0xc2,0x6c,0x9c,0xd0,0xd8,0x9d,
            ],
        );
    }

    #[test]
    fn incremental_sha1_matches_single_buffer_hashing() {
        let data = b"The quick brown fox jumps over the lazy dog";
        let expected = sha1_digest(data);
        let mut hasher = Sha1::new();
        hasher.update(&data[..9]);
        hasher.update(&data[9..27]);
        hasher.update(&data[27..]);
        assert_eq!(hasher.finalize(), expected);
    }

    fn download(path: &str, url: &str) -> DownloadArtifact {
        DownloadArtifact {
            relative_path: path.into(),
            url: url.into(),
            expected_size: Some(4096),
            expected_sha1: [0; 20],
        }
    }

    #[test]
    fn allows_https_downloads_only_from_exact_trusted_hosts() {
        let item = download("libraries/game.jar", "https://libraries.minecraft.net/game.jar");
        assert_eq!(item.validate(&["libraries.minecraft.net"]), Ok(()));
        assert_eq!(item.validate(&["minecraft.net"]), Err(DownloadError::UntrustedHost));
        assert_eq!(item.validate(&["libraries.minecraft.net.evil.example"]), Err(DownloadError::UntrustedHost));
    }

    #[test]
    fn rejects_path_traversal_and_absolute_download_targets() {
        for path in ["../outside.jar", "mods/../../outside.jar", "/absolute.jar", "mods\\outside.jar"] {
            assert_eq!(download(path, "https://libraries.minecraft.net/file").validate(&["libraries.minecraft.net"]),
                Err(DownloadError::UnsafePath));
        }
    }

    #[test]
    fn rejects_unencrypted_or_userinfo_download_urls() {
        assert_eq!(download("a.jar", "http://libraries.minecraft.net/a.jar").validate(&["libraries.minecraft.net"]),
            Err(DownloadError::InvalidUrl));
        assert_eq!(download("a.jar", "https://user@libraries.minecraft.net/a.jar").validate(&["libraries.minecraft.net"]),
            Err(DownloadError::InvalidUrl));
    }

    struct MockIntegrityProvider {
        size: u64,
        sha1: [u8; 20],
    }

    impl ArtifactIntegrityProvider for MockIntegrityProvider {
        type Error = ();

        fn file_size(&mut self, _relative_path: &str) -> Result<u64, Self::Error> {
            Ok(self.size)
        }

        fn sha1_file(&mut self, _relative_path: &str) -> Result<[u8; 20], Self::Error> {
            Ok(self.sha1)
        }
    }

    #[test]
    fn accepts_downloads_only_after_size_and_hash_match() {
        let artifact = DownloadArtifact {
            relative_path: "libraries/a.jar".into(),
            url: "https://libraries.minecraft.net/a.jar".into(),
            expected_size: Some(12),
            expected_sha1: [7; 20],
        };
        let mut verifier = MockIntegrityProvider { size: 12, sha1: [7; 20] };
        assert_eq!(verify_downloaded_artifact(&artifact, &mut verifier), Ok(()));
    }

    #[test]
    fn rejects_downloads_with_wrong_size_or_hash() {
        let artifact = DownloadArtifact {
            relative_path: "libraries/a.jar".into(),
            url: "https://libraries.minecraft.net/a.jar".into(),
            expected_size: Some(12),
            expected_sha1: [7; 20],
        };
        let mut wrong_size = MockIntegrityProvider { size: 13, sha1: [7; 20] };
        assert_eq!(
            verify_downloaded_artifact(&artifact, &mut wrong_size),
            Err(ArtifactVerificationError::SizeMismatch),
        );
        let mut wrong_hash = MockIntegrityProvider { size: 12, sha1: [8; 20] };
        assert_eq!(
            verify_downloaded_artifact(&artifact, &mut wrong_hash),
            Err(ArtifactVerificationError::Sha1Mismatch),
        );
    }

    #[test]
    fn rejects_duplicate_download_destinations() {
        let items = [
            download("libraries/a.jar", "https://libraries.minecraft.net/a.jar"),
            download("libraries/a.jar", "https://libraries.minecraft.net/b.jar"),
        ];
        assert_eq!(validate_download_plan(&items, &["libraries.minecraft.net"]), Err(DownloadError::DuplicatePath));
    }
}
