//! GitHub backend abstraction over the `gh` CLI.
//!
//! The trait, shared types and signatures are final; implementations land in T03.

use std::path::{Path, PathBuf};

use crate::error::Result;

/// A GitHub release as returned by the REST API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhRelease {
    pub id: u64,
    pub tag_name: String,
    pub html_url: String,
    pub upload_url: String,
}

/// A single asset attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhReleaseAsset {
    pub id: u64,
    pub name: String,
    pub browser_download_url: String,
}

/// A repository file fetched from the GitHub contents API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub content: String,
    pub sha: String,
}

/// Input describing the release asset that must exist remotely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsureAssetInput {
    pub tag: String,
    pub name: String,
    pub body: String,
    pub asset_name: String,
    pub asset_path: PathBuf,
    pub force: bool,
}

/// Result of ensuring a release asset exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedRelease {
    pub release_id: u64,
    pub tag: String,
    pub created_release: bool,
    pub uploaded_asset_id: u64,
    pub release_url: String,
    pub asset_url: String,
}

/// Every GitHub interaction the crate performs, mockable in tests.
pub trait GhRunner {
    fn check_auth(&self) -> Result<()>;

    fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<Option<GhRelease>>;

    fn create_release(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        name: &str,
        body: &str,
    ) -> Result<GhRelease>;

    fn list_release_assets(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
    ) -> Result<Vec<GhReleaseAsset>>;

    fn upload_release_asset(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        asset_path: &Path,
        clobber: bool,
    ) -> Result<()>;

    fn delete_release(&self, owner: &str, repo: &str, release_id: u64) -> Result<()>;

    fn delete_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<()>;

    fn delete_release_asset(&self, owner: &str, repo: &str, asset_id: u64) -> Result<()>;

    fn get_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> Result<Option<RemoteFile>>;

    fn put_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
        message: &str,
        content: &str,
        sha: Option<&str>,
    ) -> Result<String>;
}

/// Production [`GhRunner`] backed by the local `gh` executable.
pub struct CliGhRunner;

#[allow(unused_variables)]
impl GhRunner for CliGhRunner {
    fn check_auth(&self) -> Result<()> {
        todo!()
    }

    fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<Option<GhRelease>> {
        todo!()
    }

    fn create_release(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        name: &str,
        body: &str,
    ) -> Result<GhRelease> {
        todo!()
    }

    fn list_release_assets(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
    ) -> Result<Vec<GhReleaseAsset>> {
        todo!()
    }

    fn upload_release_asset(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        asset_path: &Path,
        clobber: bool,
    ) -> Result<()> {
        todo!()
    }

    fn delete_release(&self, owner: &str, repo: &str, release_id: u64) -> Result<()> {
        todo!()
    }

    fn delete_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<()> {
        todo!()
    }

    fn delete_release_asset(&self, owner: &str, repo: &str, asset_id: u64) -> Result<()> {
        todo!()
    }

    fn get_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> Result<Option<RemoteFile>> {
        todo!()
    }

    fn put_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
        message: &str,
        content: &str,
        sha: Option<&str>,
    ) -> Result<String> {
        todo!()
    }
}

/// Creates or reuses a release and uploads the requested asset.
#[allow(unused_variables)]
pub fn ensure_release_asset<R: GhRunner>(
    gh: &R,
    owner: &str,
    repo: &str,
    input: &EnsureAssetInput,
) -> Result<UploadedRelease> {
    todo!()
}

/// Rolls back a release or asset created by [`ensure_release_asset`].
#[allow(unused_variables)]
pub fn cleanup_uploaded_release<R: GhRunner>(
    gh: &R,
    owner: &str,
    repo: &str,
    uploaded: &UploadedRelease,
) -> Result<()> {
    todo!()
}
