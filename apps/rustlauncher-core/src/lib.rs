#![no_std]

extern crate alloc;

use alloc::{string::{String, ToString}, vec::Vec};

/// Minecraft Java generations supported by the initial launcher core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JavaGeneration {
    Java8,
    Java17,
    Java21,
}

impl JavaGeneration {
    pub const fn major(self) -> u8 {
        match self { Self::Java8 => 8, Self::Java17 => 17, Self::Java21 => 21 }
    }
}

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
    pub java: JavaGeneration,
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
    InvalidMemoryRange,
    MemoryLimitExceeded,
    IncompatibleJava,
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
        if self.min_memory_mb == 0 || self.max_memory_mb < self.min_memory_mb {
            return Err(ProfileError::InvalidMemoryRange);
        }
        // Keep profile configuration bounded; the kernel must still enforce
        // actual available-memory limits before starting a JVM.
        if self.max_memory_mb > 1_048_576 { return Err(ProfileError::MemoryLimitExceeded); }
        if self.game_version.starts_with("1.8.")
            && self.java != JavaGeneration::Java8 {
            return Err(ProfileError::IncompatibleJava);
        }
        if self.game_version.starts_with("26.")
            && self.java != JavaGeneration::Java21 {
            return Err(ProfileError::IncompatibleJava);
        }
        Ok(())
    }
}

fn contains_control(value: &str) -> bool {
    value.chars().any(|ch| ch.is_control())
}

/// Resolved files and metadata. Network/download code will populate this only
/// after validating hashes and the version manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchArtifacts {
    pub main_class: String,
    pub class_path: Vec<String>,
    pub assets_directory: String,
    pub asset_index: String,
    pub natives_directory: String,
    pub version_type: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AccountSession {
    pub username: String,
    pub uuid: String,
    // Keep credentials out of Debug output and out of persistent profiles.
    access_token: String,
}

impl AccountSession {
    pub fn new(username: String, uuid: String, access_token: String) -> Result<Self, LaunchError> {
        if username.trim().is_empty() || uuid.trim().is_empty() || access_token.is_empty() {
            return Err(LaunchError::InvalidAccountSession);
        }
        if contains_control(&username) || contains_control(&uuid) || contains_control(&access_token) {
            return Err(LaunchError::InvalidAccountSession);
        }
        Ok(Self { username, uuid, access_token })
    }
}

impl core::fmt::Debug for AccountSession {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AccountSession")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchError {
    InvalidProfile(ProfileError),
    InvalidAccountSession,
    MissingMainClass,
    EmptyClassPath,
    InvalidArtifacts,
}

/// An argv-based process request. No shell command string is ever created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub executable: String,
    pub working_directory: String,
    pub arguments: Vec<String>,
}

impl LaunchPlan {
    pub fn build(
        profile: &GameProfile,
        artifacts: &LaunchArtifacts,
        account: &AccountSession,
    ) -> Result<Self, LaunchError> {
        profile.validate().map_err(LaunchError::InvalidProfile)?;
        if artifacts.main_class.trim().is_empty() { return Err(LaunchError::MissingMainClass); }
        if artifacts.class_path.is_empty() { return Err(LaunchError::EmptyClassPath); }
        if artifacts.assets_directory.is_empty() || artifacts.asset_index.is_empty()
            || artifacts.natives_directory.is_empty() || artifacts.version_type.is_empty()
            || artifacts.class_path.iter().any(|path| path.is_empty() || contains_control(path)) {
            return Err(LaunchError::InvalidArtifacts);
        }

        let class_path = artifacts.class_path.join(":");
        let mut arguments = Vec::new();
        arguments.push(alloc::format!("-Xms{}M", profile.min_memory_mb));
        arguments.push(alloc::format!("-Xmx{}M", profile.max_memory_mb));
        arguments.push("-Djava.awt.headless=false".to_string());
        arguments.push(alloc::format!("-Djava.library.path={}", artifacts.natives_directory));
        arguments.push("-cp".to_string());
        arguments.push(class_path);
        arguments.push(artifacts.main_class.clone());

        // Values are separate argv entries, so spaces and shell metacharacters
        // cannot turn into additional commands.
        arguments.extend([
            "--username".to_string(), account.username.clone(),
            "--version".to_string(), profile.game_version.clone(),
            "--gameDir".to_string(), profile.game_directory.clone(),
            "--assetsDir".to_string(), artifacts.assets_directory.clone(),
            "--assetIndex".to_string(), artifacts.asset_index.clone(),
            "--uuid".to_string(), account.uuid.clone(),
            "--accessToken".to_string(), account.access_token.clone(),
            "--userType".to_string(), "msa".to_string(),
            "--versionType".to_string(), artifacts.version_type.clone(),
        ]);

        Ok(Self {
            executable: profile.java_executable.clone(),
            working_directory: profile.game_directory.clone(),
            arguments,
        })
    }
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
            java: JavaGeneration::Java8,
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
            assets_directory: "assets".into(),
            asset_index: "1.8".into(),
            natives_directory: "natives".into(),
            version_type: "release".into(),
        }
    }

    fn account() -> AccountSession {
        AccountSession::new("Player".into(), "00000000-0000-0000-0000-000000000000".into(),
            "secret-token".into()).unwrap()
    }

    #[test]
    fn builds_an_argument_vector_without_shell_interpolation() {
        let mut p = profile();
        p.game_directory = "/games/Minecraft; do-not-run".into();
        let plan = LaunchPlan::build(&p, &artifacts(), &account()).unwrap();
        assert_eq!(plan.working_directory, "/games/Minecraft; do-not-run");
        assert!(plan.arguments.iter().any(|arg| arg == "/games/Minecraft; do-not-run"));
        assert!(!plan.arguments.iter().any(|arg| arg == "do-not-run"));
    }

    #[test]
    fn requires_java_8_for_minecraft_18() {
        let mut p = profile();
        p.java = JavaGeneration::Java21;
        assert_eq!(p.validate(), Err(ProfileError::IncompatibleJava));
    }

    #[test]
    fn requires_java_21_for_minecraft_26() {
        let mut p = profile();
        p.game_version = "26.1".into();
        p.java = JavaGeneration::Java8;
        assert_eq!(p.validate(), Err(ProfileError::IncompatibleJava));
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
    fn rejects_missing_runtime_artifacts() {
        let mut a = artifacts();
        a.class_path.clear();
        assert_eq!(LaunchPlan::build(&profile(), &a, &account()), Err(LaunchError::EmptyClassPath));
    }

    #[test]
    fn account_debug_redacts_access_token() {
        let rendered = alloc::format!("{:?}", account());
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("secret-token"));
    }

    #[test]
    fn rejects_control_characters_in_process_paths() {
        let mut p = profile();
        p.java_executable = "/runtime/java\nmalicious".into();
        assert_eq!(p.validate(), Err(ProfileError::InvalidPath));
    }
}
