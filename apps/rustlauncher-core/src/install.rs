//! Transactional, integrity-checked installation of launcher artifacts.
//!
//! The operating system provides the actual network and storage implementation.
//! The core validates the complete plan first, downloads each file to a private
//! staging path, verifies its size and SHA-1, and only then asks the backend to
//! atomically promote it to the final path.

extern crate alloc;

use alloc::{format, string::String};

use crate::{validate_download_plan, DownloadArtifact, DownloadError};

const STAGING_DIRECTORY: &str = ".rustlauncher-staging";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStage {
    Download,
    ReadSize,
    ReadSha1,
    Commit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallError<E> {
    InvalidPlan(DownloadError),
    Backend {
        artifact_index: usize,
        stage: InstallStage,
        error: E,
    },
    SizeMismatch {
        artifact_index: usize,
        expected: u64,
        actual: u64,
    },
    Sha1Mismatch {
        artifact_index: usize,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstallSummary {
    pub installed_files: usize,
    pub verified_bytes: u64,
}

/// Platform adapter for a single artifact transfer.
///
/// download_to_staging must stream the response rather than buffer the entire
/// file in RAM. It must reject non-HTTPS URLs and validate every redirect
/// destination against trusted_hosts before following it. The staging path
/// must be truncated/recreated for each call.
///
/// commit_staged_file must atomically replace or create destination_path on
/// the same filesystem. A failed transfer must never expose an incomplete
/// file at the destination path.
pub trait ArtifactInstallBackend {
    type Error;

    fn download_to_staging(
        &mut self,
        artifact: &DownloadArtifact,
        staging_path: &str,
        trusted_hosts: &[&str],
    ) -> Result<(), Self::Error>;

    fn file_size(&mut self, staging_path: &str) -> Result<u64, Self::Error>;

    fn sha1_file(&mut self, staging_path: &str) -> Result<[u8; 20], Self::Error>;

    fn commit_staged_file(
        &mut self,
        staging_path: &str,
        destination_path: &str,
    ) -> Result<(), Self::Error>;

    /// Best-effort cleanup; called after every failed stage.
    fn discard_staged_file(&mut self, staging_path: &str);
}

fn staging_path(index: usize) -> String {
    format!("{STAGING_DIRECTORY}/{index:08x}.part")
}

/// Installs a complete, prevalidated download plan.
///
/// Every artifact is verified before it is committed to its final path.
/// Earlier successfully committed files remain installed if a later artifact
/// fails; each individual file is transactional.
pub fn install_download_plan<B: ArtifactInstallBackend>(
    artifacts: &[DownloadArtifact],
    trusted_hosts: &[&str],
    backend: &mut B,
) -> Result<InstallSummary, InstallError<B::Error>> {
    validate_download_plan(artifacts, trusted_hosts)
        .map_err(InstallError::InvalidPlan)?;

    let mut summary = InstallSummary::default();

    for (index, artifact) in artifacts.iter().enumerate() {
        let temporary = staging_path(index);

        if let Err(error) = backend.download_to_staging(artifact, &temporary, trusted_hosts) {
            backend.discard_staged_file(&temporary);
            return Err(InstallError::Backend {
                artifact_index: index,
                stage: InstallStage::Download,
                error,
            });
        }

        if let Some(expected) = artifact.expected_size {
            let actual = match backend.file_size(&temporary) {
                Ok(actual) => actual,
                Err(error) => {
                    backend.discard_staged_file(&temporary);
                    return Err(InstallError::Backend {
                        artifact_index: index,
                        stage: InstallStage::ReadSize,
                        error,
                    });
                }
            };
            if actual != expected {
                backend.discard_staged_file(&temporary);
                return Err(InstallError::SizeMismatch {
                    artifact_index: index,
                    expected,
                    actual,
                });
            }
        }

        let actual_sha1 = match backend.sha1_file(&temporary) {
            Ok(hash) => hash,
            Err(error) => {
                backend.discard_staged_file(&temporary);
                return Err(InstallError::Backend {
                    artifact_index: index,
                    stage: InstallStage::ReadSha1,
                    error,
                });
            }
        };
        if actual_sha1 != artifact.expected_sha1 {
            backend.discard_staged_file(&temporary);
            return Err(InstallError::Sha1Mismatch { artifact_index: index });
        }

        if let Err(error) = backend.commit_staged_file(&temporary, &artifact.relative_path) {
            backend.discard_staged_file(&temporary);
            return Err(InstallError::Backend {
                artifact_index: index,
                stage: InstallStage::Commit,
                error,
            });
        }

        summary.installed_files += 1;
        if let Some(size) = artifact.expected_size {
            summary.verified_bytes = summary.verified_bytes.saturating_add(size);
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;
    use crate::sha1_digest;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum MockError {
        MissingSource,
        UntrustedHost,
        Storage,
        Transfer,
    }

    #[derive(Default)]
    struct MockInstaller {
        sources: BTreeMap<String, Vec<u8>>,
        staging: BTreeMap<String, Vec<u8>>,
        installed: BTreeMap<String, Vec<u8>>,
        fail_after_partial_write: bool,
        fail_commit: bool,
    }

    impl ArtifactInstallBackend for MockInstaller {
        type Error = MockError;

        fn download_to_staging(
            &mut self,
            artifact: &DownloadArtifact,
            staging_path: &str,
            trusted_hosts: &[&str],
        ) -> Result<(), Self::Error> {
            let authority = artifact.url
                .strip_prefix("https://")
                .and_then(|value| value.split('/').next())
                .ok_or(MockError::UntrustedHost)?;
            if !trusted_hosts.iter().any(|host| *host == authority) {
                return Err(MockError::UntrustedHost);
            }
            let bytes = self.sources.get(&artifact.url)
                .cloned()
                .ok_or(MockError::MissingSource)?;
            self.staging.insert(staging_path.into(), bytes);
            if self.fail_after_partial_write {
                return Err(MockError::Transfer);
            }
            Ok(())
        }

        fn file_size(&mut self, staging_path: &str) -> Result<u64, Self::Error> {
            self.staging.get(staging_path)
                .map(|bytes| bytes.len() as u64)
                .ok_or(MockError::Storage)
        }

        fn sha1_file(&mut self, staging_path: &str) -> Result<[u8; 20], Self::Error> {
            self.staging.get(staging_path)
                .map(|bytes| sha1_digest(bytes))
                .ok_or(MockError::Storage)
        }

        fn commit_staged_file(
            &mut self,
            staging_path: &str,
            destination_path: &str,
        ) -> Result<(), Self::Error> {
            if self.fail_commit { return Err(MockError::Storage); }
            let bytes = self.staging.remove(staging_path).ok_or(MockError::Storage)?;
            self.installed.insert(destination_path.into(), bytes);
            Ok(())
        }

        fn discard_staged_file(&mut self, staging_path: &str) {
            self.staging.remove(staging_path);
        }
    }

    fn artifact(path: &str, url: &str, bytes: &[u8]) -> DownloadArtifact {
        DownloadArtifact {
            relative_path: path.into(),
            url: url.into(),
            expected_size: Some(bytes.len() as u64),
            expected_sha1: sha1_digest(bytes),
        }
    }

    fn backend_with(artifacts: &[DownloadArtifact], sources: &[&[u8]]) -> MockInstaller {
        let mut backend = MockInstaller::default();
        for (artifact, bytes) in artifacts.iter().zip(sources.iter()) {
            backend.sources.insert(artifact.url.clone(), bytes.to_vec());
        }
        backend
    }

    #[test]
    fn commits_only_fully_verified_artifacts() {
        let first = artifact(
            "versions/1.8.9/1.8.9.jar",
            "https://piston-data.mojang.com/client.jar",
            b"minecraft-client",
        );
        let second = artifact(
            "libraries/example/library.jar",
            "https://libraries.minecraft.net/library.jar",
            b"library",
        );
        let plan = [first.clone(), second.clone()];
        let mut backend = backend_with(&plan, &[b"minecraft-client", b"library"]);

        let result = install_download_plan(
            &plan,
            &["piston-data.mojang.com", "libraries.minecraft.net"],
            &mut backend,
        ).unwrap();

        assert_eq!(result.installed_files, 2);
        assert_eq!(result.verified_bytes, 23);
        assert_eq!(backend.installed.get(&first.relative_path).unwrap(), b"minecraft-client");
        assert_eq!(backend.installed.get(&second.relative_path).unwrap(), b"library");
        assert!(backend.staging.is_empty());
    }

    #[test]
    fn rejects_wrong_size_and_deletes_staged_file() {
        let mut item = artifact(
            "libraries/example/library.jar",
            "https://libraries.minecraft.net/library.jar",
            b"actual bytes",
        );
        item.expected_size = Some(999);
        let plan = [item];
        let mut backend = backend_with(&plan, &[b"actual bytes"]);

        let result = install_download_plan(
            &plan,
            &["libraries.minecraft.net"],
            &mut backend,
        );

        assert_eq!(result, Err(InstallError::SizeMismatch {
            artifact_index: 0,
            expected: 999,
            actual: 12,
        }));
        assert!(backend.installed.is_empty());
        assert!(backend.staging.is_empty());
    }

    #[test]
    fn rejects_wrong_sha1_and_deletes_staged_file() {
        let mut item = artifact(
            "libraries/example/library.jar",
            "https://libraries.minecraft.net/library.jar",
            b"actual bytes",
        );
        item.expected_sha1 = [0xAA; 20];
        let plan = [item];
        let mut backend = backend_with(&plan, &[b"actual bytes"]);

        let result = install_download_plan(
            &plan,
            &["libraries.minecraft.net"],
            &mut backend,
        );

        assert_eq!(result, Err(InstallError::Sha1Mismatch { artifact_index: 0 }));
        assert!(backend.installed.is_empty());
        assert!(backend.staging.is_empty());
    }

    #[test]
    fn cleans_partial_download_after_backend_error() {
        let item = artifact(
            "libraries/example/library.jar",
            "https://libraries.minecraft.net/library.jar",
            b"actual bytes",
        );
        let plan = [item];
        let mut backend = backend_with(&plan, &[b"actual bytes"]);
        backend.fail_after_partial_write = true;

        let result = install_download_plan(
            &plan,
            &["libraries.minecraft.net"],
            &mut backend,
        );

        assert_eq!(result, Err(InstallError::Backend {
            artifact_index: 0,
            stage: InstallStage::Download,
            error: MockError::Transfer,
        }));
        assert!(backend.staging.is_empty());
        assert!(backend.installed.is_empty());
    }

    #[test]
    fn validates_the_entire_plan_before_starting_any_download() {
        let allowed = artifact(
            "libraries/allowed.jar",
            "https://libraries.minecraft.net/allowed.jar",
            b"allowed",
        );
        let blocked = artifact(
            "libraries/blocked.jar",
            "https://evil.example/blocked.jar",
            b"blocked",
        );
        let plan = [allowed.clone(), blocked];
        let mut backend = backend_with(&plan, &[b"allowed", b"blocked"]);

        let result = install_download_plan(
            &plan,
            &["libraries.minecraft.net"],
            &mut backend,
        );

        assert_eq!(result, Err(InstallError::InvalidPlan(DownloadError::UntrustedHost)));
        assert!(backend.staging.is_empty());
        assert!(backend.installed.is_empty());
    }
}
